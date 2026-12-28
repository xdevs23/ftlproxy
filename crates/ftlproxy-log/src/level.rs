// SPDX-License-Identifier: GPL-3.0-only

use crate::event::Event;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Lifecycle,
    Trace,
}

impl Event {
    #[must_use]
    pub fn level(&self) -> Level {
        match self {
            Event::Serving { .. }
            | Event::AcceptFailed { .. }
            | Event::PeerRefused { .. }
            | Event::ControlStream { .. }
            | Event::ConnectionFailed { .. }
            | Event::FrontendConnected
            | Event::FrontendGone
            | Event::Relay { .. }
            | Event::SharedRegionAbsent { .. }
            | Event::RelayFailed { .. } => Level::Lifecycle,
            Event::SessionStream { .. }
            | Event::SessionOpened { .. }
            | Event::SessionRefused { .. }
            | Event::Call { .. }
            | Event::CallRefused { .. }
            | Event::CallDenied { .. }
            | Event::Request { .. }
            | Event::SessionHeld { .. }
            | Event::MemoryBound { .. }
            | Event::MemoryUnbound { .. }
            | Event::ObjectFile { .. }
            | Event::FileMapping { .. }
            | Event::Region { .. }
            | Event::FileRegion { .. }
            | Event::SessionClosed { .. }
            | Event::ExportReleased { .. }
            | Event::DisplayRedeemed { .. }
            | Event::EngineBusy { .. }
            | Event::CopierOff { .. }
            | Event::RequestFailed { .. }
            | Event::SessionFailed { .. } => Level::Trace,
        }
    }
}
