// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem;
use std::num::{NonZeroU32, NonZeroU64};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use ftlproxy_executor::Events;
use ftlproxy_host_driver::{Node, syncobj, wire_errno};
use ftlproxy_mutex_lock::lock;
use ftlproxy_thread_join::join;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, QueueId, SessionEvent, TimelineId};
use rustix::event::epoll::{self, CreateFlags, EventData, EventFlags};
use rustix::event::{EventfdFlags, eventfd};
use vm_memory::MmapRegion;

use crate::{BannedQueues, Timelines, query_queue_banned};

pub(crate) type QueueBanned = Arc<dyn Fn(&dyn Node, u32) -> Result<bool, Errno> + Send + Sync>;

type RetainedMap = HashMap<QueueId, VecDeque<(u64, Vec<Arc<MmapRegion>>)>>;

const MAIL: u64 = u64::MAX;
const TIMELINE_WATCH_BASE: u64 = 1u64 << 32;

const READY: usize = 16;

pub(crate) struct Fences {
    node: Arc<dyn Node>,
    events: Events,
    exported_timelines: Arc<Timelines>,
    banned: BannedQueues,
    queue_banned: QueueBanned,
    timelines: HashMap<QueueId, Timeline>,
    retained: Arc<Mutex<RetainedMap>>,
    lost: Arc<AtomicBool>,
    active_watches: Arc<Mutex<HashSet<(TimelineId, u64)>>>,
    next_watch: u64,
    reporter: Option<Reporter>,
}

struct Timeline {
    host_handle: Option<u32>,
    syncobj: u32,
    eventfd: OwnedFd,
    submitted: u64,
}

struct Reporter {
    mail: Sender<Mail>,
    wake: Arc<OwnedFd>,
    watcher_id: u64,
    failed: Receiver<Errno>,
    thread: JoinHandle<()>,
}

enum Mail {
    Track {
        queue: QueueId,
        host_handle: Option<u32>,
        syncobj: u32,
        eventfd: OwnedFd,
    },
    Untrack {
        queue: QueueId,
    },
    WatchTimeline {
        token: u64,
        timeline: TimelineId,
        point: u64,
        eventfd: OwnedFd,
    },
}

struct Tracked {
    host_handle: Option<u32>,
    syncobj: u32,
    eventfd: OwnedFd,
    reported: u64,
    banned: bool,
}

struct WatchedTimeline {
    timeline: TimelineId,
    point: u64,
    eventfd: OwnedFd,
}

impl Fences {
    pub(crate) fn new(
        node: Arc<dyn Node>,
        events: Events,
        exported_timelines: Arc<Timelines>,
        banned: BannedQueues,
        queue_banned: QueueBanned,
        lost: Arc<AtomicBool>,
    ) -> Fences {
        Fences {
            node,
            events,
            exported_timelines,
            banned,
            queue_banned,
            timelines: HashMap::new(),
            retained: Arc::default(),
            lost,
            active_watches: Arc::default(),
            next_watch: TIMELINE_WATCH_BASE,
            reporter: None,
        }
    }

    pub(crate) fn syncobj(&self, queue: QueueId) -> Option<u32> {
        self.timelines.get(&queue).map(|timeline| timeline.syncobj)
    }

    pub(crate) fn next(
        &mut self,
        queue: QueueId,
        host_handle: Option<u32>,
    ) -> Result<(u32, Fence), Errno> {
        if !self.timelines.contains_key(&queue) {
            let timeline = self.create(queue, host_handle)?;
            drop(self.timelines.insert(queue, timeline));
        }
        let timeline = &self.timelines[&queue];
        let point = NonZeroU64::MIN.saturating_add(timeline.submitted);
        Ok((timeline.syncobj, Fence { queue, point }))
    }

    pub(crate) fn submitted(&mut self, fence: Fence) -> Result<(), Errno> {
        self.submitted_with_retained(fence, Vec::new())
    }

    pub(crate) fn submitted_with_retained(
        &mut self,
        fence: Fence,
        regions: Vec<Arc<MmapRegion>>,
    ) -> Result<(), Errno> {
        let Some(timeline) = self.timelines.get_mut(&fence.queue) else {
            mem::forget(regions);
            return Err(Errno::EIO);
        };
        let point = fence.point.get();
        let pushed = !regions.is_empty();
        if pushed {
            lock(&self.retained)
                .entry(fence.queue)
                .or_default()
                .push_back((point, regions));
        }
        if let Err(errno) = syncobj::register_eventfd(
            &*self.node,
            timeline.syncobj,
            point,
            timeline.eventfd.as_fd(),
        ) {
            if pushed {
                let mut map = lock(&self.retained);
                if let Some(entries) = map.get_mut(&fence.queue) {
                    if entries.back().is_some_and(|(entry, _)| *entry == point) {
                        mem::forget(entries.pop_back());
                    }
                    if entries.is_empty() {
                        drop(map.remove(&fence.queue));
                    }
                }
            }
            return Err(errno);
        }
        timeline.submitted = point;
        Ok(())
    }

    pub(crate) fn wait_retained(&mut self, queue: Option<QueueId>) -> Result<(), Errno> {
        struct WaitTarget {
            queue: QueueId,
            timeline: Option<(Option<u32>, u32)>,
            max_point: u64,
        }
        let targets: Vec<WaitTarget> = {
            let map = lock(&self.retained);
            map.iter()
                .filter(|(q, entries)| {
                    queue.is_none_or(|target| **q == target) && !entries.is_empty()
                })
                .filter_map(|(&q, entries)| {
                    let max_point = entries.iter().map(|(point, _)| *point).max()?;
                    let timeline = self.timelines.get(&q).map(|t| (t.host_handle, t.syncobj));
                    Some(WaitTarget {
                        queue: q,
                        timeline,
                        max_point,
                    })
                })
                .collect()
        };
        for WaitTarget {
            queue: q,
            timeline,
            max_point,
        } in targets
        {
            let Some((host_handle, syncobj)) = timeline else {
                forget_retained(&self.retained, queue);
                return Err(Errno::EIO);
            };
            if let Err(errno) = syncobj::wait_timeline(&*self.node, syncobj, max_point) {
                forget_retained(&self.retained, queue);
                return Err(errno);
            }
            if let Some(host_handle) = host_handle {
                let banned = self.banned.is_banned(q)
                    || match query_queue_banned(
                        |node, handle| (self.queue_banned)(node, handle),
                        &*self.node,
                        host_handle,
                    ) {
                        Ok(true) => {
                            self.banned.emit_if_open(q, &self.events);
                            true
                        }
                        Ok(false) => false,
                        Err(_) => true,
                    };
                if banned {
                    forget_retained(&self.retained, queue);
                    return Err(Errno::EIO);
                }
            }
            let released = take_retained_up_to(&self.retained, q, max_point);
            drop(released);
        }
        Ok(())
    }

    pub(crate) fn drain(&mut self, queue: QueueId) -> Result<(), Errno> {
        if self.lost.load(Ordering::Acquire) {
            forget_retained(&self.retained, Some(queue));
            Ok(())
        } else {
            self.wait_retained(Some(queue))
        }
    }

    pub(crate) fn remove(&mut self, queue: QueueId) -> Result<(), Errno> {
        self.drain(queue)?;
        if self.timelines.remove(&queue).is_none() {
            return Ok(());
        }
        self.post(Mail::Untrack { queue })
    }

    pub(crate) fn is_watching_timeline(&self, timeline: TimelineId, point: u64) -> bool {
        lock(&self.active_watches).contains(&(timeline, point))
    }

    pub(crate) fn watch_timeline(
        &mut self,
        timeline: TimelineId,
        syncobj: u32,
        point: u64,
    ) -> Result<(), Errno> {
        if self.is_watching_timeline(timeline, point) {
            return Ok(());
        }
        let token = self.next_watch;
        let next = token
            .checked_add(1)
            .filter(|&next| next < MAIL)
            .ok_or(Errno::ENOMEM)?;
        let eventfd =
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(wire_errno)?;
        syncobj::register_eventfd(&*self.node, syncobj, point, eventfd.as_fd())?;
        assert!(
            lock(&self.active_watches).insert((timeline, point)),
            "deduplicated timeline watch must not already exist"
        );
        if let Err(errno) = self.post(Mail::WatchTimeline {
            token,
            timeline,
            point,
            eventfd,
        }) {
            assert!(
                lock(&self.active_watches).remove(&(timeline, point)),
                "just-inserted timeline watch must be present"
            );
            return Err(errno);
        }
        self.next_watch = next;
        Ok(())
    }

    pub(crate) fn stop(&mut self) -> bool {
        let Some(Reporter {
            mail,
            wake,
            watcher_id,
            failed,
            thread,
        }) = self.reporter.take()
        else {
            return false;
        };
        self.exported_timelines.unregister_watcher(watcher_id);
        drop(mail);
        if rustix::io::write(&wake, &1u64.to_ne_bytes()).is_ok() {
            join(thread);
            failed.try_recv().is_ok()
        } else {
            true
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.reporter
            .as_ref()
            .is_some_and(|reporter| reporter.failed.try_recv() != Err(TryRecvError::Empty))
    }

    fn create(&mut self, queue: QueueId, host_handle: Option<u32>) -> Result<Timeline, Errno> {
        let handle = syncobj::create(&*self.node, false)?;
        let eventfd =
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(wire_errno)?;
        let tracked = eventfd
            .try_clone()
            .map_err(|error| ftlproxy_executor::errno(&error))?;
        self.post(Mail::Track {
            queue,
            host_handle,
            syncobj: handle,
            eventfd: tracked,
        })?;
        Ok(Timeline {
            host_handle,
            syncobj: handle,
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
        let wake = Arc::new(
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(wire_errno)?,
        );
        let woken = wake
            .try_clone()
            .map_err(|error| ftlproxy_executor::errno(&error))?;
        epoll::add(&epoll, &woken, EventData::new_u64(MAIL), EventFlags::IN).map_err(wire_errno)?;
        let watcher_id = self.exported_timelines.register_watcher(wake.clone())?;
        let (mail, inbox) = mpsc::channel();
        let (failure, failed) = mpsc::channel();
        let context = ReportContext {
            node: self.node.clone(),
            exported_timelines: self.exported_timelines.clone(),
            retained: self.retained.clone(),
            active_watches: self.active_watches.clone(),
            banned: self.banned.clone(),
            queue_banned: self.queue_banned.clone(),
            events: self.events.clone(),
        };
        let spawned = thread::Builder::new().name("fences".into()).spawn(move || {
            let Err(errno) = report(&context, &epoll, &woken, &inbox) else {
                return;
            };
            let _session_gone = failure.send(errno);
            (context.events)(SessionEvent::Lost(errno));
        });
        let Ok(thread) = spawned else {
            self.exported_timelines.unregister_watcher(watcher_id);
            return Err(Errno::ENOMEM);
        };
        Ok(Reporter {
            mail,
            wake,
            watcher_id,
            failed,
            thread,
        })
    }
}

impl Drop for Fences {
    fn drop(&mut self) {
        let reporter_failed = self.stop();
        if reporter_failed || self.lost.load(Ordering::Acquire) {
            forget_retained(&self.retained, None);
        } else if self.wait_retained(None).is_err() {
            self.lost.store(true, Ordering::Release);
            forget_retained(&self.retained, None);
        }
    }
}

struct ReportContext {
    node: Arc<dyn Node>,
    exported_timelines: Arc<Timelines>,
    retained: Arc<Mutex<RetainedMap>>,
    active_watches: Arc<Mutex<HashSet<(TimelineId, u64)>>>,
    banned: BannedQueues,
    queue_banned: QueueBanned,
    events: Events,
}

fn report(
    context: &ReportContext,
    epoll: &OwnedFd,
    woken: &OwnedFd,
    inbox: &Receiver<Mail>,
) -> Result<(), Errno> {
    let mut tracked = HashMap::new();
    let mut watched = HashMap::new();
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
                if !read_mail(&*context.node, epoll, inbox, &mut tracked, &mut watched)? {
                    return Ok(());
                }
                prune_released(
                    epoll,
                    &context.exported_timelines,
                    &context.active_watches,
                    &mut watched,
                )?;
                continue;
            }
            if data >= TIMELINE_WATCH_BASE {
                let Some(watch) = watched.remove(&data) else {
                    continue;
                };
                drain(&watch.eventfd)?;
                epoll::delete(epoll, &watch.eventfd).map_err(wire_errno)?;
                assert!(
                    lock(&context.active_watches).remove(&(watch.timeline, watch.point)),
                    "fired timeline watch must be tracked as active"
                );
                (context.events)(SessionEvent::TimelineSignalled {
                    timeline: watch.timeline,
                    point: watch.point,
                });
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
            if let Some(fence) = completed(&*context.node, queue, timeline)? {
                if !timeline.banned {
                    if context.banned.is_banned(queue) {
                        timeline.banned = true;
                    } else if let Some(host_handle) = timeline.host_handle
                        && query_queue_banned(
                            |node, handle| (context.queue_banned)(node, handle),
                            &*context.node,
                            host_handle,
                        )?
                    {
                        context.banned.emit_if_open(queue, &context.events);
                        timeline.banned = true;
                    }
                }
                if timeline.banned && forget_if_retained(&context.retained, queue) {
                    return Err(Errno::EIO);
                }
                let released = take_retained_up_to(&context.retained, queue, fence.point.get());
                drop(released);
                (context.events)(SessionEvent::FenceSignalled(fence));
            }
        }
    }
}

fn prune_released(
    epoll: &OwnedFd,
    timelines: &Timelines,
    active_watches: &Mutex<HashSet<(TimelineId, u64)>>,
    watched: &mut HashMap<u64, WatchedTimeline>,
) -> Result<(), Errno> {
    let released: Vec<u64> = watched
        .iter()
        .filter_map(|(&token, watch)| (!timelines.contains(watch.timeline)).then_some(token))
        .collect();
    for token in released {
        if let Some(watch) = watched.remove(&token) {
            epoll::delete(epoll, &watch.eventfd).map_err(wire_errno)?;
            assert!(
                lock(active_watches).remove(&(watch.timeline, watch.point)),
                "released timeline watch must be tracked as active"
            );
        }
    }
    Ok(())
}

fn read_mail(
    node: &dyn Node,
    epoll: &OwnedFd,
    inbox: &Receiver<Mail>,
    tracked: &mut HashMap<QueueId, Tracked>,
    watched: &mut HashMap<u64, WatchedTimeline>,
) -> Result<bool, Errno> {
    loop {
        match inbox.try_recv() {
            Ok(Mail::Track {
                queue,
                host_handle,
                syncobj,
                eventfd,
            }) => {
                let data = EventData::new_u64(queue.0.get().into());
                epoll::add(epoll, &eventfd, data, EventFlags::IN).map_err(wire_errno)?;
                let timeline = Tracked {
                    host_handle,
                    syncobj,
                    eventfd,
                    reported: 0,
                    banned: false,
                };
                let _none_for_an_untracked_queue = tracked.insert(queue, timeline);
            }
            Ok(Mail::Untrack { queue }) => {
                if let Some(timeline) = tracked.remove(&queue) {
                    epoll::delete(epoll, &timeline.eventfd).map_err(wire_errno)?;
                    syncobj::destroy(node, timeline.syncobj)?;
                }
            }
            Ok(Mail::WatchTimeline {
                token,
                timeline,
                point,
                eventfd,
            }) => {
                let data = EventData::new_u64(token);
                epoll::add(epoll, &eventfd, data, EventFlags::IN).map_err(wire_errno)?;
                let entry = WatchedTimeline {
                    timeline,
                    point,
                    eventfd,
                };
                assert!(
                    watched.insert(token, entry).is_none(),
                    "unique timeline watch token"
                );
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
    let point = syncobj::query_timeline(node, timeline.syncobj)?;
    let Some(point) = NonZeroU64::new(point).filter(|point| point.get() > timeline.reported) else {
        return Ok(None);
    };
    timeline.reported = point.get();
    Ok(Some(Fence { queue, point }))
}

fn take_retained_up_to(
    retained: &Mutex<RetainedMap>,
    queue: QueueId,
    point: u64,
) -> Vec<Vec<Arc<MmapRegion>>> {
    let mut released = Vec::new();
    let mut map = lock(retained);
    if let Some(entries) = map.get_mut(&queue) {
        while entries
            .front()
            .is_some_and(|(entry_point, _)| *entry_point <= point)
        {
            if let Some((_, regions)) = entries.pop_front() {
                released.push(regions);
            }
        }
        if entries.is_empty() {
            drop(map.remove(&queue));
        }
    }
    released
}

fn forget_if_retained(retained: &Mutex<RetainedMap>, queue: QueueId) -> bool {
    let removed = lock(retained).remove(&queue);
    match removed {
        Some(entries) if !entries.is_empty() => {
            mem::forget(entries);
            true
        }
        _ => false,
    }
}

fn forget_retained(retained: &Mutex<RetainedMap>, queue: Option<QueueId>) {
    let leaked: Vec<VecDeque<(u64, Vec<Arc<MmapRegion>>)>> = {
        let mut map = lock(retained);
        match queue {
            Some(queue) => map.remove(&queue).into_iter().collect(),
            None => mem::take(&mut *map).into_values().collect(),
        }
    };
    mem::forget(leaked);
}
