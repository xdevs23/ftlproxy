// SPDX-License-Identifier: GPL-2.0-only

//! The `/dev/ftlproxy-display` misc device file implementation.

use core::ffi::CStr;
use core::ptr::NonNull;

use ftlproxy_display_uapi::{
    DisplayToken, ExportBuffer, ExportTimeline, Release, SignalAcquire, SyncBuffer, WaitRelease,
    DISPLAY_DEVICE_NAME, IOCTL_EXPORT_BUFFER, IOCTL_EXPORT_TIMELINE, IOCTL_RELEASE,
    IOCTL_SIGNAL_ACQUIRE, IOCTL_SYNC_BUFFER, IOCTL_WAIT_RELEASE,
};
use ftlproxy_guest::display::{self, ExportedBuffer};
use ftlproxy_guest::share;
use ftlproxy_guest::timeline::WaitChoice;
use ftlproxy_guest::{Backend, Wait};
use ftlproxy_wire::{Errno, Reply, Request, SessionId};
use kernel::error::{from_err_ptr, to_result};
use kernel::new_mutex;
use kernel::prelude::*;
use kernel::sync::{Arc, Mutex};
use kernel::uaccess::{UserPtr, UserSlice};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::display_fence::{self, ChainNode, DisplayWatchRoom, SyncobjRef};
use crate::errno::{errno, error};
use crate::fence::{self, FenceRef};
use crate::forward;
use crate::gem::ObjectRef;
use crate::link::{Link, ReplyFrame, Unanswered};
use crate::share::ObjectSharing;
use crate::sys;

/// Device node name passed to `MiscDeviceOptions` (`/dev/ftlproxy-display`).
pub const DEVICE_NAME: &CStr = c"ftlproxy-display";

const _: () = {
    let expected = DISPLAY_DEVICE_NAME.as_bytes();
    let actual = DEVICE_NAME.to_bytes();
    assert!(expected.len() == actual.len());
    let mut index = 0;
    while index < expected.len() {
        assert!(expected[index] == actual[index]);
        index += 1;
    }
};

/// State of one open `/dev/ftlproxy-display` file descriptor.
#[pin_data]
pub struct DisplayFile {
    #[pin]
    state: Mutex<DisplayState>,
}

struct DisplayState {
    bound: Option<BoundSession>,
    buffers: KVec<ExportedBufferEntry>,
    timelines: KVec<ExportedTimelineEntry>,
}

struct BoundSession {
    link: Arc<Link>,
    session: SessionId,
}

struct ExportedBufferEntry {
    token: DisplayToken,
    object: ObjectRef,
}

struct ExportedTimelineEntry {
    token: DisplayToken,
    syncobj: Arc<SyncobjRef>,
}

impl Drop for DisplayState {
    fn drop(&mut self) {
        if let Some(bound) = self.bound.take() {
            bound.link.close_session(bound.session);
        }
    }
}

impl DisplayFile {
    /// Allocates and initializes state for a newly opened `/dev/ftlproxy-display` file.
    pub fn open() -> Result<Pin<KBox<Self>>> {
        KBox::pin_init(
            pin_init!(Self {
                state <- new_mutex!(DisplayState {
                    bound: None,
                    buffers: KVec::new(),
                    timelines: KVec::new(),
                }),
            }),
            GFP_KERNEL,
        )
    }

    /// Dispatches one ioctl on `/dev/ftlproxy-display`.
    pub fn ioctl(&self, cmd: u32, arg: usize) -> Result<isize> {
        match cmd {
            IOCTL_EXPORT_BUFFER => self.export_buffer(arg)?,
            IOCTL_SYNC_BUFFER => self.sync_buffer(arg)?,
            IOCTL_EXPORT_TIMELINE => self.export_timeline(arg)?,
            IOCTL_SIGNAL_ACQUIRE => self.signal_acquire(arg)?,
            IOCTL_WAIT_RELEASE => self.wait_release(arg)?,
            IOCTL_RELEASE => self.release(arg)?,
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }

    fn ensure_session(&self, link: &Arc<Link>) -> Result<SessionId> {
        {
            let state = self.state.lock();
            if let Some(bound) = &state.bound {
                if bound.link.id() != link.id() {
                    return Err(EXDEV);
                }
                bound.link.check(bound.session)?;
                return Ok(bound.session);
            }
        }
        let opened = link.open_session()?;
        let mut state = self.state.lock();
        if let Some(existing) = &state.bound {
            let matches = existing.link.id() == link.id();
            let session = existing.session;
            drop(state);
            link.close_session(opened);
            if !matches {
                return Err(EXDEV);
            }
            link.check(session)?;
            return Ok(session);
        }
        state.bound = Some(BoundSession {
            link: link.clone(),
            session: opened,
        });
        Ok(opened)
    }

    fn export_buffer(&self, arg: usize) -> Result {
        let mut args: ExportBuffer = read_user(arg)?;
        let dmabuf_fd = display::validate_export_buffer(&args).map_err(error)?;
        let object = dmabuf_object(dmabuf_fd)?;
        let link = object.link_arc();
        let session = self.ensure_session(&link)?;
        {
            let mut sharing = ObjectSharing::new(DisplayBackend::new(&link, session), &object);
            share::import(&mut sharing).map_err(error)?;
        }
        let object_id = object.id(Some(session)).map_err(error)?;
        let mut backend = DisplayBackend::new(&link, session);
        let ExportedBuffer { token, size } =
            display::export_buffer(&mut backend, object_id).map_err(error)?;
        {
            let mut state = self.state.lock();
            let entry = ExportedBufferEntry { token, object };
            if state.buffers.push(entry, GFP_KERNEL).is_err() {
                drop(state);
                release_best_effort(&mut backend, token);
                return Err(ENOMEM);
            }
        }
        args.token = token;
        args.size = size;
        if let Err(err) = write_user(arg, &args) {
            let removed = {
                let mut state = self.state.lock();
                remove_buffer(&mut state.buffers, token)
            };
            release_best_effort(&mut backend, token);
            drop(removed);
            return Err(err);
        }
        Ok(())
    }

    fn sync_buffer(&self, arg: usize) -> Result {
        let args: SyncBuffer = read_user(arg)?;
        let token = display::validate_sync_buffer(&args).map_err(error)?;
        let (link, session) = {
            let state = self.state.lock();
            if !state.buffers.iter().any(|entry| entry.token == token) {
                return Err(ENOENT);
            }
            let bound = state.bound.as_ref().ok_or(ENOENT)?;
            (bound.link.clone(), bound.session)
        };
        let mut backend = DisplayBackend::new(&link, session);
        display::sync_buffer(&mut backend, token).map_err(error)
    }

    fn export_timeline(&self, arg: usize) -> Result {
        let mut args: ExportTimeline = read_user(arg)?;
        let (drm_fd, syncobj_handle) = display::validate_export_timeline(&args).map_err(error)?;
        let (link, syncobj) = lookup_syncobj(drm_fd, syncobj_handle)?;
        let session = self.ensure_session(&link)?;
        let mut backend = DisplayBackend::new(&link, session);
        let token = display::export_timeline(&mut backend).map_err(error)?;
        {
            let mut state = self.state.lock();
            let entry = ExportedTimelineEntry { token, syncobj };
            if state.timelines.push(entry, GFP_KERNEL).is_err() {
                drop(state);
                release_best_effort(&mut backend, token);
                return Err(ENOMEM);
            }
        }
        args.token = token;
        if let Err(err) = write_user(arg, &args) {
            let removed = {
                let mut state = self.state.lock();
                remove_timeline(&mut state.timelines, token)
            };
            release_best_effort(&mut backend, token);
            drop(removed);
            return Err(err);
        }
        Ok(())
    }

    fn signal_acquire(&self, arg: usize) -> Result {
        let args: SignalAcquire = read_user(arg)?;
        let (token, point) = display::validate_signal_acquire(&args).map_err(error)?;
        let (link, session, syncobj) = {
            let state = self.state.lock();
            let entry = state
                .timelines
                .iter()
                .find(|entry| entry.token == token)
                .ok_or(ENOENT)?;
            let bound = state.bound.as_ref().ok_or(ENOENT)?;
            (bound.link.clone(), bound.session, entry.syncobj.clone())
        };
        let after = resolve_acquire_fence(&syncobj, point, link.id())?;
        let mut backend = DisplayBackend::new(&link, session);
        display::signal_acquire(&mut backend, token, point, after).map_err(error)
    }

    fn wait_release(&self, arg: usize) -> Result {
        let args: WaitRelease = read_user(arg)?;
        let (token, point) = display::validate_wait_release(&args).map_err(error)?;
        let chain = if point > 0 {
            Some(ChainNode::new()?)
        } else {
            None
        };
        let fence = display_fence::new_fence(point)?;
        let room = DisplayWatchRoom::new()?;
        let (link, session, syncobj, watch_id) = {
            let state = self.state.lock();
            let entry = state
                .timelines
                .iter()
                .find(|entry| entry.token == token)
                .ok_or(ENOENT)?;
            let bound = state.bound.as_ref().ok_or(ENOENT)?;
            let watch_id = bound
                .link
                .add_display_watch(bound.session, token, point, fence.clone(), room)
                .map_err(error)?;
            (
                bound.link.clone(),
                bound.session,
                entry.syncobj.clone(),
                watch_id,
            )
        };
        let mut backend = DisplayBackend::new(&link, session);
        if let Err(err) = display::wait_release(&mut backend, token, point) {
            link.cancel_display_watch(watch_id);
            return Err(error(err));
        }
        syncobj.install(&fence, point, chain);
        Ok(())
    }

    fn release(&self, arg: usize) -> Result {
        let args: Release = read_user(arg)?;
        let token = display::validate_release(&args).map_err(error)?;
        let (link, session, removed_buffer, removed_timeline) = {
            let mut state = self.state.lock();
            let removed_buffer = remove_buffer(&mut state.buffers, token);
            let removed_timeline = if removed_buffer.is_none() {
                remove_timeline(&mut state.timelines, token)
            } else {
                None
            };
            if removed_buffer.is_none() && removed_timeline.is_none() {
                return Err(ENOENT);
            }
            let bound = state.bound.as_ref().ok_or(ENOENT)?;
            if removed_timeline.is_some() {
                bound.link.cancel_display_token(bound.session, token);
            }
            (
                bound.link.clone(),
                bound.session,
                removed_buffer,
                removed_timeline,
            )
        };
        let mut backend = DisplayBackend::new(&link, session);
        let result = display::release_token(&mut backend, token).map_err(error);
        drop(removed_buffer);
        drop(removed_timeline);
        result
    }
}

struct DisplayBackend<'a> {
    link: &'a Link,
    session: SessionId,
    frame: Option<ReplyFrame>,
}

impl<'a> DisplayBackend<'a> {
    fn new(link: &'a Link, session: SessionId) -> Self {
        Self {
            link,
            session,
            frame: None,
        }
    }
}

impl Backend for DisplayBackend<'_> {
    fn session(&mut self) -> Result<SessionId, Errno> {
        self.link.check(self.session).map_err(errno)?;
        Ok(self.session)
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        let frame = match self.link.call(request, reply_len, wait) {
            Ok(frame) => frame,
            Err(Unanswered::Abandoned(cause)) if wait == Wait::Killable => {
                self.link.close_session(self.session);
                return Err(errno(cause));
            }
            Err(unanswered) => return Err(errno(unanswered.error())),
        };
        self.frame.insert(frame).reply()
    }

    fn wake(&mut self) {
        self.link.wake();
    }
}

struct FileRef(NonNull<sys::file>);

impl FileRef {
    fn get(fd: i32) -> Result<Self> {
        let fd = c_uint::try_from(fd).map_err(|_| EBADF)?;
        // SAFETY: `fget` validates `fd` and returns null or a referenced `struct file`.
        let file = unsafe { sys::fget(fd) };
        NonNull::new(file).map(Self).ok_or(EBADF)
    }

    fn as_ptr(&self) -> *mut sys::file {
        self.0.as_ptr()
    }
}

impl Drop for FileRef {
    fn drop(&mut self) {
        // SAFETY: `FileRef` owns the reference acquired by `fget`.
        unsafe { sys::fput(self.0.as_ptr()) };
    }
}

fn dmabuf_object(fd: i32) -> Result<ObjectRef> {
    // SAFETY: `dma_buf_get` validates `fd` and returns an `ERR_PTR` or a referenced `dma_buf`.
    let dmabuf = from_err_ptr(unsafe { sys::dma_buf_get(fd) })?;
    // SAFETY: `dmabuf` is valid until `dma_buf_put` below.
    let gem = unsafe { sys::ftlproxy_dma_buf_object(dmabuf) };
    // SAFETY: `dma_buf_get` succeeded and transferred one reference on `dmabuf`.
    unsafe { sys::dma_buf_put(dmabuf) };
    let gem = NonNull::new(gem).ok_or(EINVAL)?;
    // SAFETY: `ftlproxy_dma_buf_object` took a GEM reference transferred to `ObjectRef::adopt`.
    unsafe { ObjectRef::adopt(gem) }.map_err(error)
}

fn lookup_syncobj(drm_fd: i32, handle: u32) -> Result<(Arc<Link>, Arc<SyncobjRef>)> {
    let file = FileRef::get(drm_fd)?;
    // SAFETY: `file` is a live `struct file` reference for the duration of this call.
    let drm_file =
        NonNull::new(unsafe { sys::ftlproxy_drm_file_of(file.as_ptr()) }).ok_or(EINVAL)?;
    // SAFETY: `ftlproxy_drm_file_of` verified `file->f_op == &ftlproxy_fops`, so `drm_file` is a
    // live DRM file of this module while `file` is held.
    let link = unsafe { forward::link_of_drm_file(drm_file.as_ptr()) }.ok_or(EINVAL)?;
    // SAFETY: `drm_file` is open while `file` is held; `drm_syncobj_find` returns a referenced
    // `drm_syncobj` or null.
    let syncobj =
        NonNull::new(unsafe { sys::drm_syncobj_find(drm_file.as_ptr(), handle) }).ok_or(ENOENT)?;
    // SAFETY: `drm_syncobj_find` returned a fresh reference transferred to `SyncobjRef`.
    let syncobj = Arc::new(unsafe { SyncobjRef::adopt(syncobj) }, GFP_KERNEL)?;
    Ok((link, syncobj))
}

fn resolve_acquire_fence(
    syncobj: &SyncobjRef,
    point: u64,
    link_id: u64,
) -> Result<Option<(SessionId, ftlproxy_wire::session::Fence)>> {
    // SAFETY: `syncobj` holds a valid `drm_syncobj` reference; `ftlproxy_syncobj_fence_get`
    // returns null or a referenced `dma_fence`.
    let mut fence_ptr = unsafe { sys::ftlproxy_syncobj_fence_get(syncobj.as_ptr()) };
    if fence_ptr.is_null() {
        return Err(EINVAL);
    }
    if point > 0 {
        // SAFETY: `fence_ptr` is a valid referenced `dma_fence`. On success,
        // `dma_fence_chain_find_seqno` updates `fence_ptr` (possibly to null if already
        // signalled) and manages its reference; on failure, `fence_ptr` still holds our reference.
        let found = unsafe { sys::dma_fence_chain_find_seqno(&mut fence_ptr, point) };
        if let Err(err) = to_result(found) {
            if !fence_ptr.is_null() {
                // SAFETY: `dma_fence_chain_find_seqno` failed, leaving our reference intact.
                unsafe { sys::ftlproxy_dma_fence_put(fence_ptr) };
            }
            return Err(err);
        }
    }
    // SAFETY: `fence_ptr` is either null (point already signalled) or a referenced `dma_fence`.
    let Some(fence) = (unsafe { FenceRef::adopt(fence_ptr) }) else {
        return Ok(None);
    };
    match fence::classify_any(&fence, link_id) {
        WaitChoice::AlreadySignaled => Ok(None),
        WaitChoice::HostFence(render_session, host_fence) => Ok(Some((render_session, host_fence))),
        WaitChoice::WaitInGuest => {
            // SAFETY: `fence` is valid while `FenceRef` lives; `c_long::MAX` is
            // `MAX_SCHEDULE_TIMEOUT`.
            let waited = unsafe { sys::dma_fence_wait_timeout(fence.as_ptr(), true, c_long::MAX) };
            if let Ok(waited) = c_int::try_from(waited) {
                if waited < 0 {
                    return Err(Error::from_errno(waited));
                }
            }
            Ok(None)
        }
    }
}

fn release_best_effort(backend: &mut DisplayBackend<'_>, token: DisplayToken) {
    if let Err(errno) = display::release_token(backend, token) {
        pr_warn!(
            "ftlproxy-display: failed to release token after local error: {}\n",
            errno.get()
        );
    }
}

fn remove_buffer(
    buffers: &mut KVec<ExportedBufferEntry>,
    token: DisplayToken,
) -> Option<ObjectRef> {
    let index = buffers.iter().position(|entry| entry.token == token)?;
    let last = buffers.pop()?;
    let removed = match buffers.get_mut(index) {
        Some(slot) => core::mem::replace(slot, last),
        None => last,
    };
    Some(removed.object)
}

fn remove_timeline(
    timelines: &mut KVec<ExportedTimelineEntry>,
    token: DisplayToken,
) -> Option<Arc<SyncobjRef>> {
    let index = timelines.iter().position(|entry| entry.token == token)?;
    let last = timelines.pop()?;
    let removed = match timelines.get_mut(index) {
        Some(slot) => core::mem::replace(slot, last),
        None => last,
    };
    Some(removed.syncobj)
}

fn read_user<T: Default + FromBytes + IntoBytes>(arg: usize) -> Result<T> {
    let mut value = T::default();
    UserSlice::new(UserPtr::from_addr(arg), size_of::<T>())
        .reader()
        .read_slice(value.as_mut_bytes())?;
    Ok(value)
}

fn write_user<T: IntoBytes + Immutable>(arg: usize, value: &T) -> Result {
    UserSlice::new(UserPtr::from_addr(arg), size_of::<T>())
        .writer()
        .write_slice(value.as_bytes())
}
