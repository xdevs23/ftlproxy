// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex};

use ftlproxy_mutex_lock::lock;

pub(crate) struct RecordedRequests<T>(Arc<Mutex<Vec<T>>>);

impl<T> Clone for RecordedRequests<T> {
    fn clone(&self) -> Self {
        RecordedRequests(Arc::clone(&self.0))
    }
}

impl<T> Default for RecordedRequests<T> {
    fn default() -> Self {
        RecordedRequests(Arc::default())
    }
}

impl<T> RecordedRequests<T> {
    pub(crate) fn push(&self, seen: T) {
        lock(&self.0).push(seen);
    }

    pub(crate) fn take(&self) -> Vec<T> {
        std::mem::take(&mut lock(&self.0))
    }

    pub(crate) fn clear(&self) {
        lock(&self.0).clear();
    }
}
