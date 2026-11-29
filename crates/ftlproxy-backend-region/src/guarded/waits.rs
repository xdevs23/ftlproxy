// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Condvar, Mutex, PoisonError};

use ftlproxy_mutex_lock::lock;

#[derive(Default)]
pub(super) struct Waits {
    begun: Mutex<usize>,
    changed: Condvar,
}

impl Waits {
    pub(super) fn begin(&self) {
        *lock(&self.begun) += 1;
        self.changed.notify_all();
    }

    pub(super) fn wait_begun(&self, count: usize) {
        let begun = (self.changed).wait_while(lock(&self.begun), |begun| *begun < count);
        drop(begun.unwrap_or_else(PoisonError::into_inner));
    }
}
