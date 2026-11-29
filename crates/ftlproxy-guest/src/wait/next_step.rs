// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_wire::Errno;
use ftlproxy_wire::session::WatchId;

use super::{Target, Waits, WatchState};

pub(super) struct Watching {
    target: Target,
    started: Option<Result<WatchId, Errno>>,
}

impl Watching {
    pub(super) fn new(target: Target) -> Watching {
        Watching {
            target,
            started: None,
        }
    }

    pub(super) fn watched<W: Waits + ?Sized>(
        watching: Option<&Watching>,
        waits: &mut W,
    ) -> Watched {
        let Some(watching) = watching else {
            return Watched::Unneeded;
        };
        let state = match watching.started {
            None => return Watched::Due,
            Some(Err(failed)) => return Watched::Failed(failed),
            Some(Ok(id)) => waits.state(watching.target.session(), id),
        };
        match state {
            None | Some(WatchState::Ended(Ok(()))) => Watched::Due,
            Some(WatchState::Running | WatchState::Cancelling) => Watched::Running,
            Some(WatchState::Ended(Err(failed))) => Watched::Failed(failed),
        }
    }

    pub(super) fn start<W: Waits + ?Sized>(&mut self, waits: &mut W) {
        self.cancel(waits);
        self.started = Some(waits.watch(self.target));
    }

    pub(super) fn cancel<W: Waits + ?Sized>(&mut self, waits: &mut W) {
        if let Some(Ok(id)) = self.started.take() {
            waits.cancel(self.target.session(), id);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Watched {
    Unneeded,
    Due,
    Running,
    Failed(Errno),
}

impl Watched {
    fn failure(self) -> Option<Errno> {
        match self {
            Watched::Failed(failed) => Some(failed),
            Watched::Unneeded | Watched::Due | Watched::Running => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Queue,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    End(Result<(), Errno>),
    Watch(Slot),
    Sleep,
}

pub(super) fn step(
    holds: bool,
    interrupted: Option<Errno>,
    queue: Watched,
    value: Watched,
    ticks: u64,
) -> Step {
    if holds {
        return Step::End(Ok(()));
    }
    if let Some(errno) = interrupted {
        return Step::End(Err(errno));
    }
    if let Some(failed) = queue.failure().or(value.failure()) {
        return Step::End(Err(failed));
    }
    if queue == Watched::Due {
        return Step::Watch(Slot::Queue);
    }
    if ticks == 0 {
        return Step::End(Err(Errno::ETIME));
    }
    if value == Watched::Due {
        return Step::Watch(Slot::Value);
    }
    Step::Sleep
}
