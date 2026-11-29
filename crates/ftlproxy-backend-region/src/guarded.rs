// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Deref;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use ftlproxy_mutex_lock::lock;

use crate::state::State;

pub(crate) struct Guarded {
    state: Mutex<State>,
    changed: Condvar,
    #[cfg(test)]
    waits: waits::Waits,
}

pub(crate) struct Locked<'a> {
    state: MutexGuard<'a, State>,
    guarded: &'a Guarded,
}

impl Guarded {
    pub(crate) fn new(state: State) -> Guarded {
        Guarded {
            state: Mutex::new(state),
            changed: Condvar::new(),
            #[cfg(test)]
            waits: waits::Waits::default(),
        }
    }

    pub(crate) fn lock(&self) -> Locked<'_> {
        Locked {
            state: lock(&self.state),
            guarded: self,
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_until_waiting(&self, count: usize) {
        self.waits.wait_begun(count);
        drop(self.lock());
    }
}

impl<'a> Locked<'a> {
    pub(crate) fn change<R>(&mut self, change: impl FnOnce(&mut State) -> R) -> R {
        let result = change(&mut self.state);
        self.guarded.changed.notify_all();
        result
    }

    pub(crate) fn wait(self) -> Locked<'a> {
        #[cfg(test)]
        self.guarded.waits.begin();
        let state = self.guarded.changed.wait(self.state);
        Locked {
            state: state.unwrap_or_else(PoisonError::into_inner),
            guarded: self.guarded,
        }
    }

    pub(crate) fn wait_while(self, mut waiting: impl FnMut(&State) -> bool) -> Locked<'a> {
        let state = (self.guarded.changed).wait_while(self.state, |state| waiting(state));
        Locked {
            state: state.unwrap_or_else(PoisonError::into_inner),
            guarded: self.guarded,
        }
    }
}

impl Deref for Locked<'_> {
    type Target = State;

    fn deref(&self) -> &State {
        &self.state
    }
}

#[cfg(test)]
mod waits;
