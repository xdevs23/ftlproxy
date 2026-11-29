// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::{InProcessSession, Session};

pub trait SessionOps: Session {
    fn as_session(&mut self) -> &mut dyn Session;

    fn in_process(&mut self) -> Option<&mut dyn InProcessSession> {
        None
    }
}

impl SessionOps for dyn Session {
    fn as_session(&mut self) -> &mut dyn Session {
        self
    }
}

impl SessionOps for dyn InProcessSession {
    fn as_session(&mut self) -> &mut dyn Session {
        self
    }

    fn in_process(&mut self) -> Option<&mut dyn InProcessSession> {
        Some(self)
    }
}
