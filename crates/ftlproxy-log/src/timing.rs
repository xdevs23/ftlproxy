// SPDX-License-Identifier: GPL-3.0-only

use crate::event::Event;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    InOrder,
    OnPageFault,
}

impl Event {
    #[must_use]
    pub fn timing(&self) -> Timing {
        match self {
            Event::ObjectFile { .. } | Event::Region { .. } => Timing::OnPageFault,
            Event::Serving { .. }
            | Event::AcceptFailed { .. }
            | Event::PeerRefused { .. }
            | Event::ControlStream { .. }
            | Event::SessionStream { .. }
            | Event::ConnectionFailed { .. }
            | Event::SessionOpened { .. }
            | Event::SessionRefused { .. }
            | Event::Call { .. }
            | Event::CallRefused { .. }
            | Event::CallDenied { .. }
            | Event::Request { .. }
            | Event::SessionHeld { .. }
            | Event::CopierOff { .. }
            | Event::MemoryBound { .. }
            | Event::MemoryUnbound { .. }
            | Event::FileMapping { .. }
            | Event::FileRegion { .. }
            | Event::SessionClosed { .. }
            | Event::ExportReleased { .. }
            | Event::DisplayRedeemed { .. }
            | Event::EngineBusy { .. }
            | Event::FrontendConnected
            | Event::FrontendGone
            | Event::RequestFailed { .. }
            | Event::SessionFailed { .. }
            | Event::Relay { .. }
            | Event::SharedRegionAbsent { .. }
            | Event::RelayFailed { .. } => Timing::InOrder,
        }
    }
}
