// SPDX-License-Identifier: GPL-2.0-only

//! The polls of the files of the character devices, which find what a poll of the host file finds:
//! whether a read of it finds data.

use ftlproxy_guest::readiness::{FileWatches, Polled};
use ftlproxy_guest::wait::WatchState;
use ftlproxy_guest::Wait;
use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::{Errno, Request, SessionId};
use kernel::error::code::ERESTARTSYS;

use super::file::CharacterFile;
use crate::errno::errno;
use crate::forward::session_of;
use crate::link::Link;
use crate::sys;

/// The watches of the host files of the sessions of a link.
struct HostFiles<'a>(&'a Link);

impl FileWatches for HostFiles<'_> {
    fn watch_file(&mut self, session: SessionId) -> Result<WatchId, Errno> {
        let request = |watch| Request::WatchFile { session, watch };
        self.0.watch(session, request, Wait::Killable)
    }

    fn state(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        self.0.watch_state(session, watch)
    }

    fn cancel(&mut self, session: SessionId, watch: WatchId) {
        self.0.cancel_watch(session, watch);
    }
}

impl CharacterFile {
    /// # Safety
    ///
    /// `file` is the file of `self`, and `table` the table of a poll of it that runs.
    unsafe fn poll(&self, file: *mut sys::file, table: *mut sys::poll_table) -> sys::__poll_t {
        let forwarding = &self.forwarding;
        let link = &forwarding.link;
        // SAFETY: the caller vouches for the poll.
        unsafe { link.poll_wait(file, table) };
        let polled = match session_of(link, forwarding.file, &self.session) {
            Ok(session) => self.readiness.lock().poll(session, &mut HostFiles(link)),
            Err(interrupted) if interrupted == errno(ERESTARTSYS) => Polled::Pending,
            Err(_) => Polled::Broken,
        };
        // SAFETY: safe code cannot call C, and the functions return constants.
        unsafe {
            match polled {
                Polled::Data => sys::ftlproxy_poll_data(),
                Polled::Broken => sys::ftlproxy_poll_error(),
                Polled::Pending => 0,
            }
        }
    }

    /// Ends the watch of the host file, if one runs.
    pub(super) fn end_readiness(&self) {
        self.readiness
            .lock()
            .end(&mut HostFiles(&self.forwarding.link));
    }
}

/// # Safety
///
/// `file` is an open file of a character device of the module, and `table` the table of a poll of
/// it that runs, as `vfs_poll` passes them.
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_poll(
    file: *mut sys::file,
    table: *mut sys::poll_table,
) -> sys::__poll_t {
    // SAFETY: the caller vouches for the file and the poll.
    unsafe { CharacterFile::of(file).poll(file, table) }
}

const _: [unsafe extern "C" fn(*mut sys::file, *mut sys::poll_table) -> sys::__poll_t; 2] =
    [sys::ftlproxy_character_poll, ftlproxy_character_poll];
