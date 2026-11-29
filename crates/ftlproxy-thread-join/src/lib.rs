// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::panic;
use std::thread::{self, JoinHandle};

pub fn join(thread: JoinHandle<()>) {
    if let Err(panic) = thread.join()
        && !thread::panicking()
    {
        panic::resume_unwind(panic);
    }
}
