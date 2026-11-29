// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Mutex;

use ftlproxy_backend::{Answer, HelloReplies, Sent};
use ftlproxy_mutex_lock::lock;

#[derive(Default)]
pub struct HelloDelay(Mutex<Delays>);

#[derive(Default)]
struct Delays {
    released: u64,
    delayed: VecDeque<Answer>,
}

impl HelloDelay {
    pub fn release(&self) {
        let mut delay = lock(&self.0);
        delay.released += 1;
        delay.send();
    }
}

impl HelloReplies for HelloDelay {
    fn pass(&self, answer: Answer) {
        let mut delay = lock(&self.0);
        delay.delayed.push_back(answer);
        delay.send();
    }
}

impl Delays {
    fn send(&mut self) {
        while self.released > 0
            && let Some(answer) = self.delayed.pop_front()
        {
            match answer.send() {
                Sent::Identity => self.released -= 1,
                Sent::NoIdentity => {}
            }
        }
    }
}
