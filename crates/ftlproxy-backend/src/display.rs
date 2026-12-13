// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::mem;
use std::num::NonZeroI32;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use ftlproxy_display_redeem::{PeerCredentials, Redeemer};
use ftlproxy_executor::Executor;
use ftlproxy_host_driver::wire_errno;
use ftlproxy_log::{DisplayKind, Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{ExportId, ObjectId, TimelineId};
use ftlproxy_wire::{DisplayToken, Errno, SessionId};
use rustix::rand::{GetRandomFlags, getrandom};

/// Optional operator-configured limits on live display exports for one device generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayLimits {
    pub max_exports: Option<usize>,
    pub max_bytes: Option<u64>,
}

/// Configuration for the host-side zero-copy display export redemption server.
pub struct DisplayConfig {
    pub listener: OwnedFd,
    pub limits: DisplayLimits,
}

#[derive(Clone)]
pub(crate) struct DisplayRelease {
    pub(crate) export: Arc<dyn Fn(ExportId) + Send + Sync>,
    pub(crate) timeline: Arc<dyn Fn(TimelineId) + Send + Sync>,
}

/// The live display buffer and syncobj timeline exports of one device generation.
///
/// Separate maps guarantee a buffer token can never be redeemed as a syncobj and vice versa.
/// Once closed on generation reset or drop, every entry is released on the executor and further
/// insertions are refused.
pub(crate) struct DisplayExports {
    release: DisplayRelease,
    limits: DisplayLimits,
    state: Mutex<TableState>,
}

enum TableState {
    Open(Tables),
    Closed,
}

#[derive(Default)]
struct Tables {
    buffers: HashMap<DisplayToken, ExportedBuffer>,
    timelines: HashMap<DisplayToken, ExportedTimeline>,
    timeline_tokens: HashMap<TimelineId, (SessionId, DisplayToken)>,
    watched_points: HashSet<(TimelineId, u64)>,
    total_bytes: u64,
}

#[derive(Clone, Copy)]
struct ExportedBuffer {
    owner: SessionId,
    object: ObjectId,
    export: ExportId,
    size: u64,
}

#[derive(Clone, Copy)]
struct ExportedTimeline {
    owner: SessionId,
    timeline: TimelineId,
}

impl DisplayExports {
    pub(crate) fn new(release: DisplayRelease, limits: DisplayLimits) -> DisplayExports {
        DisplayExports {
            release,
            limits,
            state: Mutex::new(TableState::Open(Tables::default())),
        }
    }

    pub(crate) fn insert_buffer(
        &self,
        owner: SessionId,
        object: ObjectId,
        export: ExportId,
        size: u64,
    ) -> Result<DisplayToken, Errno> {
        let inserted = {
            let mut state = lock(&self.state);
            match &mut *state {
                TableState::Open(tables) => try_insert_buffer(
                    tables,
                    self.limits,
                    ExportedBuffer {
                        owner,
                        object,
                        export,
                        size,
                    },
                ),
                TableState::Closed => Err(Errno::ECANCELED),
            }
        };
        if inserted.is_err() {
            (self.release.export)(export);
        }
        inserted
    }

    pub(crate) fn insert_timeline(
        &self,
        owner: SessionId,
        timeline: TimelineId,
    ) -> Result<DisplayToken, Errno> {
        let inserted = {
            let mut state = lock(&self.state);
            match &mut *state {
                TableState::Open(tables) => {
                    try_insert_timeline(tables, self.limits, ExportedTimeline { owner, timeline })
                }
                TableState::Closed => Err(Errno::ECANCELED),
            }
        };
        if inserted.is_err() {
            (self.release.timeline)(timeline);
        }
        inserted
    }

    pub(crate) fn buffer_for_session(
        &self,
        owner: SessionId,
        token: DisplayToken,
    ) -> Result<ObjectId, Errno> {
        let state = lock(&self.state);
        let TableState::Open(tables) = &*state else {
            return Err(Errno::ENOENT);
        };
        let entry = tables.buffers.get(&token).ok_or(Errno::ENOENT)?;
        (entry.owner == owner)
            .then_some(entry.object)
            .ok_or(Errno::ENOENT)
    }

    pub(crate) fn timeline_for_session(
        &self,
        owner: SessionId,
        token: DisplayToken,
    ) -> Result<TimelineId, Errno> {
        let state = lock(&self.state);
        let TableState::Open(tables) = &*state else {
            return Err(Errno::ENOENT);
        };
        let entry = tables.timelines.get(&token).ok_or(Errno::ENOENT)?;
        (entry.owner == owner)
            .then_some(entry.timeline)
            .ok_or(Errno::ENOENT)
    }

    pub(crate) fn watch_timeline(
        &self,
        owner: SessionId,
        token: DisplayToken,
        point: u64,
    ) -> Result<Option<TimelineId>, Errno> {
        let mut state = lock(&self.state);
        let TableState::Open(tables) = &mut *state else {
            return Err(Errno::ENOENT);
        };
        let entry = tables.timelines.get(&token).ok_or(Errno::ENOENT)?;
        if entry.owner != owner {
            return Err(Errno::ENOENT);
        }
        let timeline = entry.timeline;
        if tables.watched_points.contains(&(timeline, point)) {
            return Ok(None);
        }
        if let Some(max) = self.limits.max_exports
            && tables.watched_points.len() >= max
        {
            return Err(Errno::ENOSPC);
        }
        assert!(
            tables.watched_points.insert((timeline, point)),
            "deduplicated watch point cannot already exist"
        );
        Ok(Some(timeline))
    }

    pub(crate) fn unwatch_timeline(&self, timeline: TimelineId, point: u64) {
        let mut state = lock(&self.state);
        if let TableState::Open(tables) = &mut *state {
            assert!(
                tables.watched_points.remove(&(timeline, point)),
                "unwatching a point that was just registered"
            );
        }
    }

    pub(crate) fn complete_timeline_watch(
        &self,
        timeline: TimelineId,
        point: u64,
    ) -> Option<(SessionId, DisplayToken)> {
        let mut state = lock(&self.state);
        let TableState::Open(tables) = &mut *state else {
            return None;
        };
        tables
            .watched_points
            .retain(|&watched| watched != (timeline, point));
        tables.timeline_tokens.get(&timeline).copied()
    }

    pub(crate) fn release_token(&self, owner: SessionId, token: DisplayToken) -> Result<(), Errno> {
        enum Removed {
            Buffer(ExportId),
            Timeline(TimelineId),
        }

        let removed = {
            let mut state = lock(&self.state);
            let TableState::Open(tables) = &mut *state else {
                return Err(Errno::ENOENT);
            };
            if tables
                .buffers
                .get(&token)
                .is_some_and(|entry| entry.owner == owner)
                && let Some(entry) = tables.buffers.remove(&token)
            {
                tables.total_bytes = tables.total_bytes.saturating_sub(entry.size);
                Some(Removed::Buffer(entry.export))
            } else if tables
                .timelines
                .get(&token)
                .is_some_and(|entry| entry.owner == owner)
                && let Some(entry) = tables.timelines.remove(&token)
            {
                assert_eq!(
                    tables.timeline_tokens.remove(&entry.timeline),
                    Some((owner, token))
                );
                tables
                    .watched_points
                    .retain(|&(watched_timeline, _)| watched_timeline != entry.timeline);
                Some(Removed::Timeline(entry.timeline))
            } else {
                None
            }
        };

        match removed {
            Some(Removed::Buffer(export)) => {
                (self.release.export)(export);
                Ok(())
            }
            Some(Removed::Timeline(timeline)) => {
                (self.release.timeline)(timeline);
                Ok(())
            }
            None => Err(Errno::ENOENT),
        }
    }

    pub(crate) fn release_session(&self, owner: SessionId) {
        let (exports, timelines) = {
            let mut state = lock(&self.state);
            let TableState::Open(tables) = &mut *state else {
                return;
            };
            let mut exports = Vec::new();
            let mut removed_bytes = 0u64;
            tables.buffers.retain(|_, entry| {
                if entry.owner == owner {
                    exports.push(entry.export);
                    removed_bytes = removed_bytes.saturating_add(entry.size);
                    false
                } else {
                    true
                }
            });
            tables.total_bytes = tables.total_bytes.saturating_sub(removed_bytes);

            let mut timelines = Vec::new();
            tables.timelines.retain(|_, entry| {
                if entry.owner == owner {
                    timelines.push(entry.timeline);
                    false
                } else {
                    true
                }
            });
            for timeline in &timelines {
                assert!(tables.timeline_tokens.remove(timeline).is_some());
            }
            if !timelines.is_empty() {
                tables
                    .watched_points
                    .retain(|(watched_timeline, _)| !timelines.contains(watched_timeline));
            }
            (exports, timelines)
        };

        for export in exports {
            (self.release.export)(export);
        }
        for timeline in timelines {
            (self.release.timeline)(timeline);
        }
    }

    pub(crate) fn close(&self) {
        let closed = mem::replace(&mut *lock(&self.state), TableState::Closed);
        if let TableState::Open(tables) = closed {
            for entry in tables.buffers.values() {
                (self.release.export)(entry.export);
            }
            for entry in tables.timelines.values() {
                (self.release.timeline)(entry.timeline);
            }
        }
    }

    fn buffer_for_redeem(&self, token: DisplayToken) -> Result<(ExportId, u64), Errno> {
        let state = lock(&self.state);
        let TableState::Open(tables) = &*state else {
            return Err(Errno::ENOENT);
        };
        let entry = tables.buffers.get(&token).ok_or(Errno::ENOENT)?;
        Ok((entry.export, entry.size))
    }

    fn timeline_for_redeem(&self, token: DisplayToken) -> Result<TimelineId, Errno> {
        let state = lock(&self.state);
        let TableState::Open(tables) = &*state else {
            return Err(Errno::ENOENT);
        };
        let entry = tables.timelines.get(&token).ok_or(Errno::ENOENT)?;
        Ok(entry.timeline)
    }
}

impl Drop for DisplayExports {
    fn drop(&mut self) {
        self.close();
    }
}

fn try_insert_buffer(
    tables: &mut Tables,
    limits: DisplayLimits,
    entry: ExportedBuffer,
) -> Result<DisplayToken, Errno> {
    if let Some(max) = limits.max_exports
        && tables.buffers.len() + tables.timelines.len() >= max
    {
        return Err(Errno::ENOSPC);
    }
    if let Some(max) = limits.max_bytes
        && tables
            .total_bytes
            .checked_add(entry.size)
            .is_none_or(|next| next > max)
    {
        return Err(Errno::ENOMEM);
    }
    let token = mint_token(tables)?;
    assert!(
        tables.buffers.insert(token, entry).is_none(),
        "fresh display token cannot collide"
    );
    tables.total_bytes = tables.total_bytes.saturating_add(entry.size);
    Ok(token)
}

fn try_insert_timeline(
    tables: &mut Tables,
    limits: DisplayLimits,
    entry: ExportedTimeline,
) -> Result<DisplayToken, Errno> {
    if let Some(max) = limits.max_exports
        && tables.buffers.len() + tables.timelines.len() >= max
    {
        return Err(Errno::ENOSPC);
    }
    let token = mint_token(tables)?;
    assert!(
        tables.timelines.insert(token, entry).is_none(),
        "fresh display token cannot collide"
    );
    assert!(
        tables
            .timeline_tokens
            .insert(entry.timeline, (entry.owner, token))
            .is_none(),
        "fresh timeline id cannot collide"
    );
    Ok(token)
}

fn mint_token(tables: &Tables) -> Result<DisplayToken, Errno> {
    let mut bytes = [0u8; DisplayToken::LEN];
    loop {
        fill_random(&mut bytes)?;
        let token = DisplayToken(bytes);
        if !token.is_zero()
            && !tables.buffers.contains_key(&token)
            && !tables.timelines.contains_key(&token)
        {
            return Ok(token);
        }
    }
}

fn fill_random(out: &mut [u8]) -> Result<(), Errno> {
    let mut filled = 0;
    while filled < out.len() {
        match getrandom(&mut out[filled..], GetRandomFlags::empty()) {
            Ok(count) => filled += count,
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(wire_errno(error)),
        }
    }
    Ok(())
}

pub(crate) struct DisplayRedeemer<E: Executor + ?Sized> {
    executor: Arc<E>,
    display: Arc<Mutex<Arc<DisplayExports>>>,
    log: Arc<Log>,
}

impl<E: Executor + ?Sized> DisplayRedeemer<E> {
    pub(crate) fn new(
        executor: Arc<E>,
        display: Arc<Mutex<Arc<DisplayExports>>>,
        log: Arc<Log>,
    ) -> DisplayRedeemer<E> {
        DisplayRedeemer {
            executor,
            display,
            log,
        }
    }
}

impl<E: Executor + ?Sized> Redeemer for DisplayRedeemer<E> {
    fn redeem_dmabuf(
        &self,
        token: DisplayToken,
        peer: PeerCredentials,
    ) -> Result<(OwnedFd, u64), Errno> {
        let current = lock(&self.display).clone();
        let outcome: Result<(OwnedFd, u64), Errno> = (|| {
            let (export, size) = current.buffer_for_redeem(token)?;
            let files = self.executor.display_files().ok_or(Errno::EOPNOTSUPP)?;
            let fd = files.redeem_buffer(export)?;
            Ok((fd, size))
        })();
        self.log.write(LogEvent::DisplayRedeemed {
            kind: DisplayKind::Dmabuf,
            pid: peer.pid.map(NonZeroI32::get),
            uid: peer.uid,
            gid: peer.gid,
            size: outcome.as_ref().ok().map(|&(_, size)| size),
            errno: outcome.as_ref().err().map(|errno| errno.get()),
        });
        outcome
    }

    fn redeem_syncobj(&self, token: DisplayToken, peer: PeerCredentials) -> Result<OwnedFd, Errno> {
        let current = lock(&self.display).clone();
        let outcome: Result<OwnedFd, Errno> = (|| {
            let timeline = current.timeline_for_redeem(token)?;
            let files = self.executor.display_files().ok_or(Errno::EOPNOTSUPP)?;
            files.redeem_timeline(timeline)
        })();
        self.log.write(LogEvent::DisplayRedeemed {
            kind: DisplayKind::Syncobj,
            pid: peer.pid.map(NonZeroI32::get),
            uid: peer.uid,
            gid: peer.gid,
            size: None,
            errno: outcome.as_ref().err().map(|errno| errno.get()),
        });
        outcome
    }
}
