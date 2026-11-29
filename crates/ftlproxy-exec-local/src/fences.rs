// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use ftlproxy_executor::Events;
use ftlproxy_host_driver::{Node, wire_errno};
use ftlproxy_thread_join::join;
use ftlproxy_uapi::drm::{DrmSyncobjCreate, DrmSyncobjDestroy, DrmSyncobjEventfd};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, QueueId, SessionEvent};
use rustix::event::epoll::{self, CreateFlags, EventData, EventFlags};
use rustix::event::{EventfdFlags, eventfd};

use super::node::{plain, timeline_point};

const MAIL: u64 = u64::MAX;

const READY: usize = 16;

pub(crate) struct Fences {
    node: Arc<dyn Node>,
    events: Events,
    timelines: HashMap<QueueId, Timeline>,
    reporter: Option<Reporter>,
}

struct Timeline {
    syncobj: u32,
    eventfd: OwnedFd,
    submitted: u64,
}

struct Reporter {
    mail: Sender<Mail>,
    wake: OwnedFd,
    failed: Receiver<Errno>,
    thread: JoinHandle<()>,
}

enum Mail {
    Track {
        queue: QueueId,
        syncobj: u32,
        eventfd: OwnedFd,
    },
    Untrack {
        queue: QueueId,
    },
}

struct Tracked {
    syncobj: u32,
    eventfd: OwnedFd,
    reported: u64,
}

impl Fences {
    pub(crate) fn new(node: Arc<dyn Node>, events: Events) -> Fences {
        Fences {
            node,
            events,
            timelines: HashMap::new(),
            reporter: None,
        }
    }

    pub(crate) fn syncobj(&self, queue: QueueId) -> Option<u32> {
        self.timelines.get(&queue).map(|timeline| timeline.syncobj)
    }

    pub(crate) fn next(&mut self, queue: QueueId) -> Result<(u32, Fence), Errno> {
        if !self.timelines.contains_key(&queue) {
            let timeline = self.create(queue)?;
            let _none_before_the_first_point = self.timelines.insert(queue, timeline);
        }
        let timeline = &self.timelines[&queue];
        let point = NonZeroU64::MIN.saturating_add(timeline.submitted);
        Ok((timeline.syncobj, Fence { queue, point }))
    }

    pub(crate) fn submitted(&mut self, fence: Fence) -> Result<(), Errno> {
        let timeline = self.timelines.get_mut(&fence.queue).ok_or(Errno::EIO)?;
        let mut wait = DrmSyncobjEventfd {
            handle: timeline.syncobj,
            flags: 0,
            point: fence.point.get(),
            fd: timeline.eventfd.as_raw_fd(),
            pad: 0,
        };
        plain(&*self.node, &mut wait)?;
        timeline.submitted = fence.point.get();
        Ok(())
    }

    pub(crate) fn remove(&mut self, queue: QueueId) -> Result<(), Errno> {
        if self.timelines.remove(&queue).is_none() {
            return Ok(());
        }
        self.post(Mail::Untrack { queue })
    }

    pub(crate) fn failed(&self) -> bool {
        self.reporter
            .as_ref()
            .is_some_and(|reporter| reporter.failed.try_recv() != Err(TryRecvError::Empty))
    }

    fn create(&mut self, queue: QueueId) -> Result<Timeline, Errno> {
        let mut create = DrmSyncobjCreate {
            handle: 0,
            flags: 0,
        };
        plain(&*self.node, &mut create)?;
        let eventfd =
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(wire_errno)?;
        let tracked = eventfd
            .try_clone()
            .map_err(|error| ftlproxy_executor::errno(&error))?;
        self.post(Mail::Track {
            queue,
            syncobj: create.handle,
            eventfd: tracked,
        })?;
        Ok(Timeline {
            syncobj: create.handle,
            eventfd,
            submitted: 0,
        })
    }

    fn post(&mut self, mail: Mail) -> Result<(), Errno> {
        let reporter = match &mut self.reporter {
            Some(reporter) => reporter,
            None => self.reporter.insert(self.start()?),
        };
        if reporter.mail.send(mail).is_ok() {
            let _eventfd_takes_all_8_bytes =
                rustix::io::write(&reporter.wake, &1u64.to_ne_bytes()).map_err(wire_errno)?;
        }
        Ok(())
    }

    fn start(&self) -> Result<Reporter, Errno> {
        let epoll = epoll::create(CreateFlags::CLOEXEC).map_err(wire_errno)?;
        let wake =
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(wire_errno)?;
        let woken = wake
            .try_clone()
            .map_err(|error| ftlproxy_executor::errno(&error))?;
        epoll::add(&epoll, &woken, EventData::new_u64(MAIL), EventFlags::IN).map_err(wire_errno)?;
        let (mail, inbox) = mpsc::channel();
        let (failure, failed) = mpsc::channel();
        let (node, events) = (self.node.clone(), self.events.clone());
        let thread = thread::Builder::new()
            .name("fences".into())
            .spawn(move || {
                let Err(errno) = report(&*node, &epoll, &woken, &inbox, &*events) else {
                    return;
                };
                let _session_gone = failure.send(errno);
                events(SessionEvent::Lost(errno));
            })
            .map_err(|_| Errno::ENOMEM)?;
        Ok(Reporter {
            mail,
            wake,
            failed,
            thread,
        })
    }
}

impl Drop for Fences {
    fn drop(&mut self) {
        let Some(Reporter {
            mail, wake, thread, ..
        }) = self.reporter.take()
        else {
            return;
        };
        drop(mail);
        if rustix::io::write(&wake, &1u64.to_ne_bytes()).is_ok() {
            join(thread);
        }
    }
}

fn report(
    node: &dyn Node,
    epoll: &OwnedFd,
    woken: &OwnedFd,
    inbox: &Receiver<Mail>,
    events: &(dyn Fn(SessionEvent) + Sync),
) -> Result<(), Errno> {
    let mut tracked = HashMap::new();
    let idle = epoll::Event {
        flags: EventFlags::empty(),
        data: EventData::new_u64(0),
    };
    let mut ready = [idle; READY];
    loop {
        let count = match epoll::wait(epoll, &mut ready, None) {
            Ok(count) => count,
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(wire_errno(error)),
        };
        for event in &ready[..count] {
            let data = event.data.u64();
            if data == MAIL {
                drain(woken)?;
                if !read_mail(node, epoll, inbox, &mut tracked)? {
                    return Ok(());
                }
                continue;
            }
            let queue = u32::try_from(data)
                .ok()
                .and_then(NonZeroU32::new)
                .map(QueueId)
                .ok_or(Errno::EIO)?;
            let Some(timeline) = tracked.get_mut(&queue) else {
                continue;
            };
            if let Some(fence) = completed(node, queue, timeline)? {
                events(SessionEvent::FenceSignalled(fence));
            }
        }
    }
}

fn read_mail(
    node: &dyn Node,
    epoll: &OwnedFd,
    inbox: &Receiver<Mail>,
    tracked: &mut HashMap<QueueId, Tracked>,
) -> Result<bool, Errno> {
    loop {
        match inbox.try_recv() {
            Ok(Mail::Track {
                queue,
                syncobj,
                eventfd,
            }) => {
                let data = EventData::new_u64(queue.0.get().into());
                epoll::add(epoll, &eventfd, data, EventFlags::IN).map_err(wire_errno)?;
                let timeline = Tracked {
                    syncobj,
                    eventfd,
                    reported: 0,
                };
                let _none_for_an_untracked_queue = tracked.insert(queue, timeline);
            }
            Ok(Mail::Untrack { queue }) => {
                if let Some(timeline) = tracked.remove(&queue) {
                    epoll::delete(epoll, &timeline.eventfd).map_err(wire_errno)?;
                    let mut destroy = DrmSyncobjDestroy {
                        handle: timeline.syncobj,
                        pad: 0,
                    };
                    plain(node, &mut destroy)?;
                }
            }
            Err(TryRecvError::Empty) => return Ok(true),
            Err(TryRecvError::Disconnected) => return Ok(false),
        }
    }
}

fn drain(eventfd: &OwnedFd) -> Result<(), Errno> {
    let mut count = [0; size_of::<u64>()];
    match rustix::io::read(eventfd, &mut count) {
        Ok(_) | Err(rustix::io::Errno::AGAIN) => Ok(()),
        Err(error) => Err(wire_errno(error)),
    }
}

fn completed(
    node: &dyn Node,
    queue: QueueId,
    timeline: &mut Tracked,
) -> Result<Option<Fence>, Errno> {
    drain(&timeline.eventfd)?;
    let point = timeline_point(node, timeline.syncobj)?;
    let Some(point) = NonZeroU64::new(point).filter(|point| point.get() > timeline.reported) else {
        return Ok(None);
    };
    timeline.reported = point.get();
    Ok(Some(Fence { queue, point }))
}
