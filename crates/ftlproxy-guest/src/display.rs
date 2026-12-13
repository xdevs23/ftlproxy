// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Guest-side validation and wire exchanges for `/dev/ftlproxy-display`.

use ftlproxy_display_uapi::{
    DisplayToken, ExportBuffer, ExportTimeline, Release, SignalAcquire, SyncBuffer, WaitRelease,
};
use ftlproxy_wire::session::{Fence, ObjectId};
use ftlproxy_wire::{Errno, REPLY_LEN, Reply, Request, SessionId, SessionObject};

use crate::{Backend, Wait};

/// The host-assigned token and byte size of an exported display buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportedBuffer {
    /// Display token naming the exported host buffer.
    pub token: DisplayToken,
    /// Size of the exported buffer in bytes.
    pub size: u64,
}

/// Validates an [`ExportBuffer`] ioctl argument and returns the `dma-buf` file descriptor.
///
/// # Errors
///
/// Fails with `EINVAL` when `flags` is non-zero, and with `EBADF` when `dmabuf_fd` is negative.
pub const fn validate_export_buffer(args: &ExportBuffer) -> Result<i32, Errno> {
    if args.flags != 0 {
        return Err(Errno::EINVAL);
    }
    if args.dmabuf_fd < 0 {
        return Err(Errno::EBADF);
    }
    Ok(args.dmabuf_fd)
}

/// Validates an [`ExportTimeline`] ioctl argument and returns `(drm_fd, syncobj_handle)`.
///
/// # Errors
///
/// Fails with `EBADF` when `drm_fd` is negative.
pub const fn validate_export_timeline(args: &ExportTimeline) -> Result<(i32, u32), Errno> {
    if args.drm_fd < 0 {
        return Err(Errno::EBADF);
    }
    Ok((args.drm_fd, args.syncobj_handle))
}

/// Validates that `token` is non-zero.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is [`DisplayToken::ZERO`].
pub const fn validate_token(token: DisplayToken) -> Result<DisplayToken, Errno> {
    if token.is_zero() {
        return Err(Errno::EINVAL);
    }
    Ok(token)
}

/// Validates a [`SyncBuffer`] ioctl argument and returns its display token.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero.
pub const fn validate_sync_buffer(args: &SyncBuffer) -> Result<DisplayToken, Errno> {
    validate_token(args.token)
}

/// Validates a [`SignalAcquire`] ioctl argument and returns `(token, point)`.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero.
pub const fn validate_signal_acquire(args: &SignalAcquire) -> Result<(DisplayToken, u64), Errno> {
    match validate_token(args.token) {
        Ok(token) => Ok((token, args.point)),
        Err(errno) => Err(errno),
    }
}

/// Validates a [`WaitRelease`] ioctl argument and returns `(token, point)`.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero.
pub const fn validate_wait_release(args: &WaitRelease) -> Result<(DisplayToken, u64), Errno> {
    match validate_token(args.token) {
        Ok(token) => Ok((token, args.point)),
        Err(errno) => Err(errno),
    }
}

/// Validates a [`Release`] ioctl argument and returns its display token.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero.
pub const fn validate_release(args: &Release) -> Result<DisplayToken, Errno> {
    validate_token(args.token)
}

/// Exports `object` (already imported into the display session of `backend`) as a display buffer.
///
/// # Errors
///
/// Fails with the error number of the host or transport, or with `EIO` for an unexpected reply.
pub fn export_buffer(
    backend: &mut impl Backend,
    object: ObjectId,
) -> Result<ExportedBuffer, Errno> {
    let session = backend.session()?;
    let request = Request::ExportDisplayBuffer {
        object: SessionObject { session, object },
    };
    match backend.call(&request, REPLY_LEN, Wait::Killable)? {
        Reply::DisplayBufferExported { token, size } => {
            if token.is_zero() {
                return Err(Errno::EIO);
            }
            Ok(ExportedBuffer { token, size })
        }
        Reply::Failed(errno) => Err(errno),
        _ => Err(Errno::EIO),
    }
}

/// Synchronizes guest CPU writes to the exported display buffer named by `token`.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero, with the error number of the host or transport, or
/// with `EIO` for an unexpected reply.
pub fn sync_buffer(backend: &mut impl Backend, token: DisplayToken) -> Result<(), Errno> {
    let token = validate_token(token)?;
    let session = backend.session()?;
    let request = Request::SyncDisplayBuffer { session, token };
    expect_done(&backend.call(&request, REPLY_LEN, Wait::Interruptible)?)
}

/// Exports a display synchronization timeline in the display session of `backend`.
///
/// # Errors
///
/// Fails with the error number of the host or transport, or with `EIO` for an unexpected reply.
pub fn export_timeline(backend: &mut impl Backend) -> Result<DisplayToken, Errno> {
    let session = backend.session()?;
    let request = Request::ExportDisplayTimeline { session };
    match backend.call(&request, REPLY_LEN, Wait::Killable)? {
        Reply::DisplayTimelineExported { token } => {
            if token.is_zero() {
                return Err(Errno::EIO);
            }
            Ok(token)
        }
        Reply::Failed(errno) => Err(errno),
        _ => Err(Errno::EIO),
    }
}

/// Signals `point` on the exported display timeline `token`, optionally after `after` completes
/// on a rendering session's queue.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero, with the error number of the host or transport, or
/// with `EIO` for an unexpected reply.
pub fn signal_acquire(
    backend: &mut impl Backend,
    token: DisplayToken,
    point: u64,
    after: Option<(SessionId, Fence)>,
) -> Result<(), Errno> {
    let token = validate_token(token)?;
    let session = backend.session()?;
    let request = Request::SignalDisplayTimeline {
        session,
        token,
        point,
        after,
    };
    expect_done(&backend.call(&request, REPLY_LEN, Wait::Killable)?)
}

/// Arms a release watch on `point` of the exported display timeline `token`.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero, with the error number of the host or transport, or
/// with `EIO` for an unexpected reply.
pub fn wait_release(
    backend: &mut impl Backend,
    token: DisplayToken,
    point: u64,
) -> Result<(), Errno> {
    let token = validate_token(token)?;
    let session = backend.session()?;
    let request = Request::WatchDisplayTimeline {
        session,
        token,
        point,
    };
    expect_done(&backend.call(&request, REPLY_LEN, Wait::Interruptible)?)
}

/// Releases the exported display buffer or timeline named by `token`.
///
/// # Errors
///
/// Fails with `EINVAL` when `token` is zero, with the error number of the host or transport, or
/// with `EIO` for an unexpected reply.
pub fn release_token(backend: &mut impl Backend, token: DisplayToken) -> Result<(), Errno> {
    let token = validate_token(token)?;
    let session = backend.session()?;
    let request = Request::ReleaseDisplay { session, token };
    expect_done(&backend.call(&request, REPLY_LEN, Wait::Killable)?)
}

fn expect_done(reply: &Reply<&mut [u8]>) -> Result<(), Errno> {
    match reply {
        Reply::Done => Ok(()),
        Reply::Failed(errno) => Err(*errno),
        _ => Err(Errno::EIO),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::num::NonZeroU64;
    use std::collections::VecDeque;
    use std::vec::Vec;

    use ftlproxy_wire::session::QueueId;

    use super::*;

    const DISPLAY_SESSION: SessionId = SessionId(7);
    const RENDER_SESSION: SessionId = SessionId(3);
    const TOKEN: DisplayToken =
        DisplayToken([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);

    #[derive(Debug, PartialEq, Eq)]
    enum Recorded {
        ExportBuffer(SessionObject, Wait),
        SyncBuffer(SessionId, DisplayToken, Wait),
        ExportTimeline(SessionId, Wait),
        SignalTimeline(
            SessionId,
            DisplayToken,
            u64,
            Option<(SessionId, Fence)>,
            Wait,
        ),
        WatchTimeline(SessionId, DisplayToken, u64, Wait),
        Release(SessionId, DisplayToken, Wait),
    }

    #[derive(Clone, Copy)]
    enum StubReply {
        BufferExported(DisplayToken, u64),
        TimelineExported(DisplayToken),
        Done,
        Failed(Errno),
        Unexpected,
        TransportError(Errno),
    }

    struct StubBackend {
        session: Result<SessionId, Errno>,
        replies: VecDeque<StubReply>,
        recorded: Vec<Recorded>,
    }

    impl StubBackend {
        fn new(replies: &[StubReply]) -> Self {
            Self {
                session: Ok(DISPLAY_SESSION),
                replies: replies.iter().copied().collect(),
                recorded: Vec::new(),
            }
        }
    }

    impl Backend for StubBackend {
        fn session(&mut self) -> Result<SessionId, Errno> {
            self.session
        }

        fn call(
            &mut self,
            request: &Request<&[u8]>,
            reply_len: usize,
            wait: Wait,
        ) -> Result<Reply<&mut [u8]>, Errno> {
            assert_eq!(reply_len, REPLY_LEN);
            let entry = match *request {
                Request::ExportDisplayBuffer { object } => Recorded::ExportBuffer(object, wait),
                Request::SyncDisplayBuffer { session, token } => {
                    Recorded::SyncBuffer(session, token, wait)
                }
                Request::ExportDisplayTimeline { session } => {
                    Recorded::ExportTimeline(session, wait)
                }
                Request::SignalDisplayTimeline {
                    session,
                    token,
                    point,
                    after,
                } => Recorded::SignalTimeline(session, token, point, after, wait),
                Request::WatchDisplayTimeline {
                    session,
                    token,
                    point,
                } => Recorded::WatchTimeline(session, token, point, wait),
                Request::ReleaseDisplay { session, token } => {
                    Recorded::Release(session, token, wait)
                }
                _ => panic!("unexpected request"),
            };
            self.recorded.push(entry);
            match self.replies.pop_front().expect("stub reply") {
                StubReply::BufferExported(token, size) => {
                    Ok(Reply::DisplayBufferExported { token, size })
                }
                StubReply::TimelineExported(token) => Ok(Reply::DisplayTimelineExported { token }),
                StubReply::Done => Ok(Reply::Done),
                StubReply::Failed(errno) => Ok(Reply::Failed(errno)),
                StubReply::Unexpected => Ok(Reply::Held),
                StubReply::TransportError(errno) => Err(errno),
            }
        }

        fn wake(&mut self) {
            panic!("display exchanges do not wake user fences");
        }
    }

    #[test]
    fn validates_ioctl_inputs() {
        let valid_buf = ExportBuffer {
            dmabuf_fd: 5,
            flags: 0,
            token: DisplayToken::ZERO,
            size: 0,
        };
        assert_eq!(validate_export_buffer(&valid_buf), Ok(5));
        assert_eq!(
            validate_export_buffer(&ExportBuffer {
                flags: 1,
                ..valid_buf
            }),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            validate_export_buffer(&ExportBuffer {
                dmabuf_fd: -1,
                ..valid_buf
            }),
            Err(Errno::EBADF)
        );

        let valid_tl = ExportTimeline {
            drm_fd: 4,
            syncobj_handle: 9,
            token: DisplayToken::ZERO,
        };
        assert_eq!(validate_export_timeline(&valid_tl), Ok((4, 9)));
        assert_eq!(
            validate_export_timeline(&ExportTimeline {
                drm_fd: -3,
                ..valid_tl
            }),
            Err(Errno::EBADF)
        );

        assert_eq!(
            validate_sync_buffer(&SyncBuffer { token: TOKEN }),
            Ok(TOKEN)
        );
        assert_eq!(
            validate_sync_buffer(&SyncBuffer {
                token: DisplayToken::ZERO
            }),
            Err(Errno::EINVAL)
        );

        assert_eq!(
            validate_signal_acquire(&SignalAcquire {
                token: TOKEN,
                point: 42
            }),
            Ok((TOKEN, 42))
        );
        assert_eq!(
            validate_signal_acquire(&SignalAcquire {
                token: DisplayToken::ZERO,
                point: 42
            }),
            Err(Errno::EINVAL)
        );

        assert_eq!(
            validate_wait_release(&WaitRelease {
                token: TOKEN,
                point: 11
            }),
            Ok((TOKEN, 11))
        );
        assert_eq!(
            validate_wait_release(&WaitRelease {
                token: DisplayToken::ZERO,
                point: 11
            }),
            Err(Errno::EINVAL)
        );

        assert_eq!(validate_release(&Release { token: TOKEN }), Ok(TOKEN));
        assert_eq!(
            validate_release(&Release {
                token: DisplayToken::ZERO
            }),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn all_six_display_exchanges_succeed() {
        let object = ObjectId::new(12).unwrap();
        let fence = Fence {
            queue: QueueId::new(2).unwrap(),
            point: NonZeroU64::new(99).unwrap(),
        };
        let mut backend = StubBackend::new(&[
            StubReply::BufferExported(TOKEN, 4096),
            StubReply::Done,
            StubReply::TimelineExported(TOKEN),
            StubReply::Done,
            StubReply::Done,
            StubReply::Done,
        ]);

        assert_eq!(
            export_buffer(&mut backend, object),
            Ok(ExportedBuffer {
                token: TOKEN,
                size: 4096
            })
        );
        assert_eq!(sync_buffer(&mut backend, TOKEN), Ok(()));
        assert_eq!(export_timeline(&mut backend), Ok(TOKEN));
        assert_eq!(
            signal_acquire(&mut backend, TOKEN, 5, Some((RENDER_SESSION, fence))),
            Ok(())
        );
        assert_eq!(wait_release(&mut backend, TOKEN, 6), Ok(()));
        assert_eq!(release_token(&mut backend, TOKEN), Ok(()));

        assert_eq!(
            backend.recorded,
            [
                Recorded::ExportBuffer(
                    SessionObject {
                        session: DISPLAY_SESSION,
                        object,
                    },
                    Wait::Killable,
                ),
                Recorded::SyncBuffer(DISPLAY_SESSION, TOKEN, Wait::Interruptible),
                Recorded::ExportTimeline(DISPLAY_SESSION, Wait::Killable),
                Recorded::SignalTimeline(
                    DISPLAY_SESSION,
                    TOKEN,
                    5,
                    Some((RENDER_SESSION, fence)),
                    Wait::Killable,
                ),
                Recorded::WatchTimeline(DISPLAY_SESSION, TOKEN, 6, Wait::Interruptible),
                Recorded::Release(DISPLAY_SESSION, TOKEN, Wait::Killable),
            ]
        );
    }

    #[test]
    fn exchanges_reject_zero_tokens_host_errors_and_unexpected_replies() {
        let object = ObjectId::new(1).unwrap();

        let mut backend = StubBackend::new(&[]);
        assert_eq!(
            sync_buffer(&mut backend, DisplayToken::ZERO),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            signal_acquire(&mut backend, DisplayToken::ZERO, 1, None),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            wait_release(&mut backend, DisplayToken::ZERO, 1),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            release_token(&mut backend, DisplayToken::ZERO),
            Err(Errno::EINVAL)
        );
        assert_eq!(backend.recorded, Vec::<Recorded>::new());

        let mut backend = StubBackend::new(&[
            StubReply::Failed(Errno::ENOENT),
            StubReply::Unexpected,
            StubReply::BufferExported(DisplayToken::ZERO, 64),
            StubReply::TimelineExported(DisplayToken::ZERO),
            StubReply::TransportError(Errno::EINTR),
        ]);
        assert_eq!(export_buffer(&mut backend, object), Err(Errno::ENOENT));
        assert_eq!(sync_buffer(&mut backend, TOKEN), Err(Errno::EIO));
        assert_eq!(export_buffer(&mut backend, object), Err(Errno::EIO));
        assert_eq!(export_timeline(&mut backend), Err(Errno::EIO));
        assert_eq!(wait_release(&mut backend, TOKEN, 2), Err(Errno::EINTR));

        let mut dead = StubBackend::new(&[]);
        dead.session = Err(Errno::ECANCELED);
        assert_eq!(export_timeline(&mut dead), Err(Errno::ECANCELED));
        assert_eq!(dead.recorded, Vec::<Recorded>::new());
    }
}
