// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The timeline of a queue as the guest records it, from which follows when the fences that
//! the guest gives out for the work of the queue signal.
//!
//! An exec on a queue returns the point that its work signals on the timeline of the queue, and a
//! `FenceSignalled` event reports the last point that completed. The two travel on different
//! queues of the transport, so the event may come first: a fence for a point that completed
//! already signals as it is made. A timeline ends when its queue or its session goes, and every
//! fence that did not signal by then signals with the error of the end. The host reports no point
//! of a queue that it destroyed, so the timeline also has the last point that went out, until
//! which a destroy of the queue waits.
//!
//! The fence of a point that did not signal yet is one that the host can wait for itself:
//! [`host_wait`] finds the point that a syncobj waits for, so that an exec waits for it on the
//! host.

use ftlproxy_wire::session::Fence;
use ftlproxy_wire::{Errno, SessionId};

/// The timeline of one queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    submitted: u64,
    completed: u64,
    ended: Option<Errno>,
}

impl Timeline {
    /// Records that every point up to `point` completed. Points of an event only grow, and a
    /// timeline that ended stays as it ended.
    pub fn complete(&mut self, point: u64) {
        if self.ended.is_none() {
            self.completed = self.completed.max(point);
        }
    }

    /// Records that the work of `point` went out.
    pub fn submit(&mut self, point: u64) {
        self.submitted = self.submitted.max(point);
    }

    /// Whether every point that went out completed, or the timeline ended.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.ended.is_some() || self.completed >= self.submitted
    }

    /// Ends the timeline with `errno`, unless it ended before.
    pub fn end(&mut self, errno: Errno) {
        self.ended = self.ended.or(Some(errno));
    }

    /// How a fence for `point` signals now: `None` while its work runs, its result once the work
    /// completed or the timeline ended.
    pub fn signals(&self, point: u64) -> Option<Result<(), Errno>> {
        if point <= self.completed {
            Some(Ok(()))
        } else {
            self.ended.map(Err)
        }
    }
}

/// A fence behind the head of a syncobj, as [`host_wait`] takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Behind {
    /// The session and the point of the work whose fence it is, if the guest made it for work
    /// on a queue.
    pub point: Option<(SessionId, Fence)>,
    /// Whether it did not signal yet.
    pub open: bool,
}

/// How a wait for the fences behind a syncobj point proceeds across all sessions of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitChoice {
    /// Every fence on the point has already signalled.
    AlreadySignaled,
    /// Every open fence belongs to one queue of one session, with the latest point given.
    HostFence(SessionId, Fence),
    /// At least one open fence is foreign, or open fences span multiple queues or sessions.
    WaitInGuest,
}

/// Decides how a wait for the fences `behind` a syncobj point proceeds, across any session of the
/// device.
///
/// Returns [`WaitChoice::AlreadySignaled`] when no fence is open, [`WaitChoice::HostFence`] with
/// the session and highest point when every open fence is a proxy fence of a single queue of a
/// single session, and [`WaitChoice::WaitInGuest`] if any open fence is foreign or open fences
/// belong to more than one queue or session.
#[must_use]
pub fn host_wait_any(behind: impl IntoIterator<Item = Behind>) -> WaitChoice {
    let mut found: Option<(SessionId, Fence)> = None;
    for fence in behind.into_iter().filter(|fence| fence.open) {
        let next = match (fence.point, found) {
            (Some((owner, point)), None) => (owner, point),
            (Some((owner, point)), Some((kept_owner, other)))
                if owner == kept_owner && point.queue == other.queue =>
            {
                (
                    owner,
                    Fence {
                        queue: point.queue,
                        point: point.point.max(other.point),
                    },
                )
            }
            _ => return WaitChoice::WaitInGuest,
        };
        found = Some(next);
    }
    match found {
        Some((owner, fence)) => WaitChoice::HostFence(owner, fence),
        None => WaitChoice::AlreadySignaled,
    }
}

/// The point that the host waits for in place of the guest, from the fences `behind` the head of
/// a syncobj of `session`, head first.
///
/// Delegates to [`host_wait_any`] and returns `Some(fence)` only when every open fence belongs to
/// a single queue of `session`; returns `None` if all fences have signalled, any open fence is
/// foreign, or open fences belong to another session or multiple queues.
pub fn host_wait(session: SessionId, behind: impl IntoIterator<Item = Behind>) -> Option<Fence> {
    match host_wait_any(behind) {
        WaitChoice::HostFence(owner, fence) if owner == session => Some(fence),
        WaitChoice::AlreadySignaled | WaitChoice::HostFence(_, _) | WaitChoice::WaitInGuest => None,
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;

    use ftlproxy_wire::session::QueueId;

    use super::*;

    const ONE: SessionId = SessionId(1);

    fn open(session: SessionId, queue: u32, point: u64) -> Behind {
        let point = Fence {
            queue: QueueId::new(queue).unwrap(),
            point: NonZeroU64::new(point).unwrap(),
        };
        Behind {
            point: Some((session, point)),
            open: true,
        }
    }

    #[test]
    fn the_host_waits_for_the_latest_open_point_of_one_queue_of_the_session() {
        let done = Behind {
            point: None,
            open: false,
        };
        let behind = [open(ONE, 1, 2), done, open(ONE, 1, 5), open(ONE, 1, 3)];
        assert_eq!(
            host_wait(ONE, behind),
            open(ONE, 1, 5).point.map(|point| point.1)
        );
        assert_eq!(host_wait(ONE, [done]), None, "nothing to wait for");
    }

    #[test]
    fn the_guest_waits_for_mixed_queues_foreign_sessions_and_other_fences() {
        assert_eq!(host_wait(ONE, [open(ONE, 1, 2), open(ONE, 2, 2)]), None);
        assert_eq!(
            host_wait(ONE, [open(ONE, 1, 2), open(SessionId(2), 1, 2)]),
            None
        );
        let other = Behind {
            point: None,
            open: true,
        };
        assert_eq!(host_wait(ONE, [open(ONE, 1, 2), other]), None);
        let mut closed = open(SessionId(2), 1, 2);
        closed.open = false;
        assert!(
            host_wait(ONE, [closed, open(ONE, 1, 2)]).is_some(),
            "a signalled fence counts not"
        );
    }

    #[test]
    fn host_wait_any_distinguishes_signaled_single_queue_and_guest_waits() {
        let done = Behind {
            point: None,
            open: false,
        };
        assert_eq!(host_wait_any([]), WaitChoice::AlreadySignaled);
        assert_eq!(host_wait_any([done]), WaitChoice::AlreadySignaled);

        let mut closed_other = open(SessionId(2), 9, 4);
        closed_other.open = false;
        assert_eq!(
            host_wait_any([
                closed_other,
                open(ONE, 1, 2),
                open(ONE, 1, 5),
                open(ONE, 1, 3)
            ]),
            WaitChoice::HostFence(
                ONE,
                Fence {
                    queue: QueueId::new(1).unwrap(),
                    point: NonZeroU64::new(5).unwrap(),
                },
            )
        );
        assert_eq!(
            host_wait_any([open(SessionId(2), 3, 7)]),
            WaitChoice::HostFence(
                SessionId(2),
                Fence {
                    queue: QueueId::new(3).unwrap(),
                    point: NonZeroU64::new(7).unwrap(),
                },
            )
        );

        assert_eq!(
            host_wait_any([open(ONE, 1, 2), open(ONE, 2, 2)]),
            WaitChoice::WaitInGuest
        );
        assert_eq!(
            host_wait_any([open(ONE, 1, 2), open(SessionId(2), 1, 2)]),
            WaitChoice::WaitInGuest
        );
        let foreign = Behind {
            point: None,
            open: true,
        };
        assert_eq!(
            host_wait_any([open(ONE, 1, 2), foreign]),
            WaitChoice::WaitInGuest
        );
        assert_eq!(host_wait_any([foreign]), WaitChoice::WaitInGuest);
    }

    #[test]
    fn a_fence_signals_once_its_point_completed_also_before_it_was_made() {
        let mut timeline = Timeline::default();
        assert_eq!(timeline.signals(1), None);
        timeline.complete(2);
        assert_eq!(timeline.signals(1), Some(Ok(())));
        assert_eq!(timeline.signals(2), Some(Ok(())));
        assert_eq!(timeline.signals(3), None);
        timeline.complete(1);
        assert_eq!(timeline.signals(2), Some(Ok(())), "points only grow");
    }

    #[test]
    fn a_timeline_is_idle_once_every_point_that_went_out_completed_or_it_ended() {
        let mut timeline = Timeline::default();
        assert!(timeline.idle());
        timeline.submit(2);
        timeline.submit(1);
        timeline.complete(1);
        assert!(!timeline.idle());
        timeline.complete(2);
        assert!(timeline.idle());
        timeline.submit(3);
        timeline.end(Errno::ECANCELED);
        assert!(timeline.idle());
    }

    #[test]
    fn an_ended_timeline_signals_its_open_points_with_its_error() {
        let mut timeline = Timeline::default();
        timeline.complete(1);
        timeline.end(Errno::ECANCELED);
        timeline.end(Errno::EIO);
        timeline.complete(5);
        assert_eq!(timeline.signals(1), Some(Ok(())));
        assert_eq!(timeline.signals(2), Some(Err(Errno::ECANCELED)));
    }
}
