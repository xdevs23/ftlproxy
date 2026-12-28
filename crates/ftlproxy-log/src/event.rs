// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use ftlproxy_core::EngineClass;
use ftlproxy_wire::session::SessionVm;
use serde::{Deserialize, Deserializer, Serialize};
use time::OffsetDateTime;

use crate::counters::EngineCounters;
use crate::region::RegionStep;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Serving {
        version: u32,
        render: PathBuf,
        device: String,
        listener: String,
    },
    AcceptFailed {
        error: String,
    },
    PeerRefused {
        peer: String,
    },
    ControlStream {
        peer: String,
    },
    SessionStream {
        peer: String,
        session: u32,
    },
    ConnectionFailed {
        peer: String,
        error: String,
    },
    SessionOpened {
        session: u32,
    },
    SessionRefused {
        errno: u32,
    },
    Call {
        session: u32,
        nr: u32,
        selector: Option<u32>,
        errno: Option<u32>,
        #[serde(deserialize_with = "read_micros")]
        micros: u128,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue: Option<CallQueue>,
    },
    CallRefused {
        session: u32,
        nr: u32,
        selector: Option<u32>,
        errno: u32,
    },
    CallDenied {
        session: u32,
        nr: u32,
        selector: Option<u32>,
        denied: String,
    },
    Request {
        session: u32,
        #[serde(flatten)]
        request: Requested,
        errno: Option<u32>,
        replied: Option<u64>,
        #[serde(deserialize_with = "read_micros")]
        micros: u128,
    },
    SessionHeld {
        session: u32,
        #[serde(deserialize_with = "read_micros")]
        confirm_micros: u128,
        #[serde(deserialize_with = "read_micros")]
        micros: u128,
    },
    CopierOff {
        session: u32,
        step: Option<String>,
        errno: Option<u32>,
    },
    MemoryBound {
        session: u32,
        #[serde(with = "bound_vm")]
        vm: SessionVm,
        runs: Vec<GpuBytes>,
        writable: bool,
        error: Option<String>,
    },
    MemoryUnbound {
        session: u32,
        #[serde(with = "bound_vm")]
        vm: SessionVm,
        bytes: GpuBytes,
        error: Option<String>,
    },
    ObjectFile {
        session: u32,
        object: u32,
        offset: Option<u64>,
        error: Option<String>,
    },
    FileMapping {
        session: u32,
        len: u64,
        writable: Option<bool>,
        error: Option<String>,
    },
    Region {
        session: u32,
        object: u32,
        #[serde(flatten)]
        step: RegionStep,
    },
    FileRegion {
        session: u32,
        #[serde(flatten)]
        step: RegionStep,
    },
    SessionClosed {
        session: u32,
    },
    ExportReleased {
        export: u32,
        errno: Option<u32>,
    },
    DisplayRedeemed {
        kind: DisplayKind,
        pid: Option<i32>,
        uid: u32,
        gid: u32,
        size: Option<u64>,
        errno: Option<u32>,
    },
    #[serde(rename = "engine_cycles")]
    EngineBusy {
        session: u32,
        #[serde(flatten)]
        counters: EngineCounters,
    },
    FrontendConnected,
    FrontendGone,
    RequestFailed {
        error: String,
    },
    SessionFailed {
        session: u32,
        cause: Cause,
    },
    Relay {
        executor: String,
        vendor: u16,
        device: u16,
        driver: String,
    },
    SharedRegionAbsent {
        errno: u32,
    },
    RelayFailed {
        error: String,
        next_step: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayKind {
    Dmabuf,
    Syncobj,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallQueue {
    Created { id: u32, engine: EngineClass },
    Submitted { id: u32 },
    Unread,
}

fn read_micros<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u128, D::Error> {
    u64::deserialize(deserializer).map(u128::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectBytes {
    pub object: u32,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuBytes {
    pub addr: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub enum Cause {
    Lost,
    Refused {
        errno: u32,
    },
    Denied {
        why: String,
    },
    Panicked,
    Completion {
        step: CompletionStep,
        error: Option<Box<Cause>>,
    },
    RecordsDiverged {
        nr: u32,
        created: RecordedId,
    },
    ImportDiverged {
        object: u32,
    },
}

mod bound_vm {
    use std::borrow::Borrow;
    use std::num::NonZeroU32;

    use ftlproxy_wire::session::{SessionVm, VmId};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum AsWritten {
        Created(NonZeroU32),
        OfFile(FileTag),
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum FileTag {
        File,
    }

    pub(super) fn serialize<S: Serializer>(
        vm: impl Borrow<SessionVm>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let written = match *vm.borrow() {
            SessionVm::Created(id) => AsWritten::Created(id.0),
            SessionVm::OfFile => AsWritten::OfFile(FileTag::File),
        };
        written.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<SessionVm, D::Error> {
        match AsWritten::deserialize(deserializer)? {
            AsWritten::Created(id) => Ok(SessionVm::Created(VmId(id))),
            AsWritten::OfFile(FileTag::File) => Ok(SessionVm::OfFile),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum RecordedId {
    Object(u32),
    Vm(u32),
    Queue(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionStep {
    Reply,
    Start,
    Cancel,
    Watch,
    ReadBack,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum Requested {
    Read {
        bytes: ObjectBytes,
    },
    Write {
        bytes: Vec<ObjectBytes>,
    },
    ReadChanged {
        bytes: Vec<ObjectBytes>,
    },
    Watch,
    WatchQueue,
    WatchFile,
    CancelWatch,
    Export {
        object: u32,
    },
    Import {
        export: u32,
    },
    ExportTimeline,
    SignalTimeline {
        timeline: u32,
        point: u64,
    },
    WatchTimeline {
        timeline: u32,
        point: u64,
    },
    DefaultBindQueue {
        #[serde(with = "bound_vm")]
        vm: SessionVm,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Session(u32),
    Device,
    Program,
}

impl Event {
    #[must_use]
    pub fn scope(&self) -> Scope {
        match self {
            Event::SessionStream { session, .. }
            | Event::SessionOpened { session }
            | Event::Call { session, .. }
            | Event::CallRefused { session, .. }
            | Event::CallDenied { session, .. }
            | Event::Request { session, .. }
            | Event::SessionHeld { session, .. }
            | Event::CopierOff { session, .. }
            | Event::MemoryBound { session, .. }
            | Event::MemoryUnbound { session, .. }
            | Event::ObjectFile { session, .. }
            | Event::FileMapping { session, .. }
            | Event::Region { session, .. }
            | Event::FileRegion { session, .. }
            | Event::SessionClosed { session }
            | Event::EngineBusy { session, .. }
            | Event::SessionFailed { session, .. } => Scope::Session(*session),
            Event::FrontendConnected
            | Event::FrontendGone
            | Event::SharedRegionAbsent { .. }
            | Event::ExportReleased { .. }
            | Event::DisplayRedeemed { .. } => Scope::Device,
            Event::Serving { .. }
            | Event::AcceptFailed { .. }
            | Event::PeerRefused { .. }
            | Event::ControlStream { .. }
            | Event::ConnectionFailed { .. }
            | Event::SessionRefused { .. }
            | Event::RequestFailed { .. }
            | Event::Relay { .. }
            | Event::RelayFailed { .. } => Scope::Program,
        }
    }

    #[must_use]
    pub fn session(&self) -> Option<u32> {
        match self.scope() {
            Scope::Session(session) => Some(session),
            Scope::Device | Scope::Program => None,
        }
    }
}
