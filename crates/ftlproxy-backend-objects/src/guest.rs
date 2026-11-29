// SPDX-License-Identifier: GPL-3.0-only

use std::time::{Duration, Instant};

use ftlproxy_wire::Errno;

pub trait Guest: Send {
    /// # Errors
    ///
    /// Fails with `ECANCELED` once the device reset meanwhile.
    fn hold(&self) -> Result<(), Errno>;

    fn resume(&self, times: HoldTimes);
}

#[derive(Clone, Copy, Debug)]
pub struct HoldTimes {
    pub confirmed: Duration,
    pub total: Duration,
}

pub(super) struct Held<'a> {
    guest: &'a dyn Guest,
    started: Instant,
    confirmed: Duration,
}

impl<'a> Held<'a> {
    pub(super) fn new(guest: &'a dyn Guest) -> Result<Held<'a>, Errno> {
        let started = Instant::now();
        guest.hold()?;
        Ok(Held {
            guest,
            started,
            confirmed: started.elapsed(),
        })
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.guest.resume(HoldTimes {
            confirmed: self.confirmed,
            total: self.started.elapsed(),
        });
    }
}
