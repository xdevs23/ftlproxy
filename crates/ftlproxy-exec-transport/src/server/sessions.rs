// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Mutex;

use ftlproxy_mutex_lock::lock;

#[derive(Default)]
pub(super) struct Sessions(Mutex<u32>);

impl Sessions {
    pub(super) fn count(&self) -> u32 {
        *lock(&self.0)
    }

    pub(super) fn open(&self) -> Open<'_> {
        *lock(&self.0) += 1;
        Open(self)
    }
}

pub(super) struct Open<'a>(&'a Sessions);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        *lock(&self.0.0) -= 1;
    }
}
