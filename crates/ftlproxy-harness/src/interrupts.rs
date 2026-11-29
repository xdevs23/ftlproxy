// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::marker::PhantomData;
use std::os::fd::{AsFd, BorrowedFd};

use ftlproxy_report::NextStep;
use nix::sys::signal::{SigSet, SigmaskHow, Signal};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::next_step::OPEN_FILES_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Interrupt;

#[derive(Debug)]
pub(crate) struct Blocked<T> {
    pub(crate) work: T,
    pub(crate) interrupt: Option<Interrupt>,
}

pub(crate) fn while_blocked<T>(
    work: impl FnOnce(&PendingInterrupts) -> T,
) -> Result<Blocked<T>, InterruptsError> {
    let interrupts = Interrupts::block().map_err(InterruptsError::Unblockable)?;
    let work = work(&interrupts.pending);
    let interrupt = interrupts.read_every_one().then_some(Interrupt);
    Ok(Blocked { work, interrupt })
}

#[derive(Debug)]
pub(crate) enum InterruptsError {
    Unblockable(io::Error),
    Unread(io::Error),
}

impl fmt::Display for InterruptsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InterruptsError::Unblockable(_) => "cannot block SIGINT and SIGTERM for the guests",
            InterruptsError::Unread(_) => "cannot read whether SIGINT or SIGTERM arrived",
        })
    }
}

impl Error for InterruptsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            InterruptsError::Unblockable(source) | InterruptsError::Unread(source) => Some(source),
        }
    }
}

impl NextStep for InterruptsError {
    fn next_step(&self) -> &'static str {
        match self {
            InterruptsError::Unblockable(_) => OPEN_FILES_LIMIT,
            InterruptsError::Unread(_) => {
                "this is a defect of the harness, which reads the SIGINT and SIGTERM that it blocks from a signalfd of its own; keep what the harness printed"
            }
        }
    }
}

struct Interrupts {
    pending: PendingInterrupts,
    mask_before: SigSet,
    _on_its_thread: PhantomData<*const ()>,
}

pub(crate) struct PendingInterrupts(SignalFd);

impl Interrupts {
    fn block() -> io::Result<Interrupts> {
        let interrupts = SigSet::from_iter([Signal::SIGINT, Signal::SIGTERM]);
        let pending =
            SignalFd::with_flags(&interrupts, SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK)?;
        let mask_before = interrupts.thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
        Ok(Interrupts {
            pending: PendingInterrupts(pending),
            mask_before,
            _on_its_thread: PhantomData,
        })
    }

    fn read_every_one(self) -> bool {
        let mut arrived = false;
        // signalfd_read_iter and signalfd_dequeue in fs/signalfd.c of Linux, read on 2026-11-26.
        while (self.pending.0.read_signal())
            .expect("a read of an open signalfd without blocking, into room for one record, fails for no other cause than none pending, which it returns as none")
            .is_some()
        {
            arrived = true;
        }
        arrived
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        let _kernel_accepts_back_the_mask_it_returned = self.mask_before.thread_set_mask();
    }
}

impl PendingInterrupts {
    pub(crate) fn arrived(&self) -> Result<bool, InterruptsError> {
        let mut watched = [PollFd::new(self, PollFlags::IN)];
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let ready = poll(&mut watched, Some(&now))
            .map_err(|errno| InterruptsError::Unread(errno.into()))?;
        Ok(ready > 0)
    }
}

impl AsFd for PendingInterrupts {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use nix::sys::signal::raise;

    use super::*;

    #[test]
    fn an_interrupt_is_pending_for_the_work_until_it_returns() {
        let blocked = while_blocked(|pending| {
            assert!(!pending.arrived().unwrap());
            raise(Signal::SIGINT).unwrap();
            raise(Signal::SIGTERM).unwrap();
            assert!(pending.arrived().unwrap());
            pending.arrived().unwrap()
        })
        .unwrap();
        assert!(blocked.work);
        assert_eq!(blocked.interrupt, Some(Interrupt));
        let again = while_blocked(|pending| pending.arrived().unwrap()).unwrap();
        assert!(!again.work);
        assert_eq!(again.interrupt, None);
    }
}
