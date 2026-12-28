// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use ftlproxy_core::policy::UseDenied;
use ftlproxy_core::walk::{Feature, Rule, UnacceptedLength, WalkError};
use ftlproxy_log::{Cause, Event};
use ftlproxy_wire::Errno;

#[derive(Debug)]
pub enum Denied {
    Unregistered(u32),
    Walk(WalkError<&'static dyn Rule>),
    MustBeZero,
    Reserved,
    Segments,
    Use(DeniedUse),
}

impl Denied {
    #[must_use]
    pub fn errno(&self) -> Errno {
        match self {
            Denied::Walk(WalkError::Visitor(rule)) => rule.errno(),
            Denied::Use(denied) => denied.errno(),
            Denied::Unregistered(_)
            | Denied::Walk(WalkError::Length(_) | WalkError::Size { .. })
            | Denied::MustBeZero
            | Denied::Reserved
            | Denied::Segments => Errno::EINVAL,
        }
    }

    #[must_use]
    pub fn log_event(&self, session: u32, nr: u32, selector: Option<u32>) -> Event {
        Event::CallDenied {
            session,
            nr,
            selector,
            denied: self.to_string(),
        }
    }
}

impl From<&Denied> for Cause {
    fn from(denied: &Denied) -> Cause {
        Cause::Denied {
            why: denied.to_string(),
        }
    }
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Denied::Unregistered(nr) => write!(f, "ioctl {nr:#x} is not registered"),
            Denied::Walk(WalkError::Length(UnacceptedLength { min, max, got })) if min == max => {
                write!(f, "{got} argument bytes for an ioctl that accepts {min}")
            }
            Denied::Walk(WalkError::Length(UnacceptedLength { min, max, got })) => {
                write!(
                    f,
                    "{got} argument bytes for an ioctl that accepts {min} to {max}"
                )
            }
            Denied::Walk(WalkError::Size { struct_size, got }) => {
                write!(
                    f,
                    "{got} argument bytes for a struct of {struct_size} bytes"
                )
            }
            Denied::Walk(WalkError::Visitor(rule)) => {
                write!(f, "the call breaks the rule {rule:?}")
            }
            Denied::MustBeZero => f.write_str("a field that must be 0 is not"),
            Denied::Reserved => f.write_str("a reserved field is not 0"),
            Denied::Segments => {
                f.write_str("the segments do not cover exactly the bytes that the walk sends")
            }
            Denied::Use(denied) => fmt::Display::fmt(denied, f),
        }
    }
}

impl Error for Denied {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Denied::Use(denied) => Some(denied),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct DeniedUse {
    used: Box<dyn Feature>,
    denied: UseDenied,
}

impl DeniedUse {
    #[must_use]
    pub fn new(used: impl Feature, denied: UseDenied) -> DeniedUse {
        DeniedUse {
            used: Box::new(used),
            denied,
        }
    }

    #[must_use]
    pub fn errno(&self) -> Errno {
        match self.denied {
            UseDenied::Use => self.used.errno(),
            UseDenied::ForeignUse(_) => Errno::EINVAL,
        }
    }
}

impl fmt::Display for DeniedUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.denied.describe(self.used.as_ref()).fmt(f)
    }
}

impl Error for DeniedUse {}

#[cfg(test)]
mod tests;
