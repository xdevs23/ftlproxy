// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ftlproxy_executor::{
    CallError, DisplayFiles, Events, Executor, Session, discard_events, io_error,
};
use ftlproxy_host_driver::SessionCall;
use ftlproxy_host_driver::sweep::{Recorded, Replied};
use ftlproxy_wire::session::{Executed, ExportId, SessionReply, SessionRequest};
use ftlproxy_wire::{
    Called, DeviceIdentity, DrmVersion, Errno, Health, PciConfigHeader, SessionId,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(alias = "protocol")]
    pub format: u32,
    pub origin: Origin,
    pub identity: SnapshotIdentity,
    pub calls: Vec<Recorded>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Captured {
        executor: String,
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    Synthetic {
        description: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotIdentity {
    #[serde(with = "pci_config")]
    pub pci_config: PciConfigHeader,
    pub drm: SnapshotDrm,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDrm {
    pub major: i32,
    pub minor: i32,
    pub patch: i32,
    pub name: String,
    pub date: String,
    pub desc: String,
}

impl Snapshot {
    pub const FORMAT: u32 = 1;

    /// # Errors
    ///
    /// Fails when the file cannot be read, is not a snapshot, or has another format.
    pub fn read(path: &Path) -> io::Result<Snapshot> {
        let snapshot: Snapshot = serde_json::from_slice(&fs::read(path)?)?;
        if snapshot.format != Snapshot::FORMAT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "the snapshot is of format {}, this program reads format {}",
                    snapshot.format,
                    Snapshot::FORMAT
                ),
            ));
        }
        Ok(snapshot)
    }

    /// # Errors
    ///
    /// Fails when the file cannot be written.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        fs::write(path, serde_json::to_vec_pretty(self)?)
    }

    /// # Errors
    ///
    /// Fails when the executor gives no identity or opens no session.
    pub fn capture(
        executor: &dyn Executor,
        origin: Origin,
        sweep: impl FnOnce(&mut SessionCall<'_>),
    ) -> io::Result<Snapshot> {
        let identity = SnapshotIdentity::of(executor.identity().map_err(io_error)?)?;
        let mut session = executor.open(discard_events()).map_err(io_error)?;
        let mut calls = Vec::new();
        sweep(&mut |nr, args, segments| {
            let called = session
                .call(nr, args, segments)
                .map(|executed| executed.called);
            calls.push(Recorded {
                nr,
                args: args.to_vec(),
                segments: segments.to_vec(),
                reply: replied(&called),
            });
            called.ok()
        });
        Ok(Snapshot {
            format: Snapshot::FORMAT,
            origin,
            identity,
            calls,
        })
    }
}

impl SnapshotIdentity {
    fn of(device: DeviceIdentity<Vec<u8>>) -> io::Result<SnapshotIdentity> {
        let text = |bytes: Vec<u8>| {
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        };
        let drm = device.drm;
        Ok(SnapshotIdentity {
            pci_config: device.pci_config,
            drm: SnapshotDrm {
                major: drm.major,
                minor: drm.minor,
                patch: drm.patch,
                name: text(drm.name)?,
                date: text(drm.date)?,
                desc: text(drm.desc)?,
            },
        })
    }

    fn device(&self) -> DeviceIdentity<Vec<u8>> {
        let drm = &self.drm;
        DeviceIdentity {
            pci_config: self.pci_config,
            drm: DrmVersion {
                major: drm.major,
                minor: drm.minor,
                patch: drm.patch,
                name: drm.name.clone().into_bytes(),
                date: drm.date.clone().into_bytes(),
                desc: drm.desc.clone().into_bytes(),
            },
        }
    }
}

fn replied(called: &Result<Called<Vec<u8>>, CallError>) -> Replied {
    match called {
        Ok(Called {
            result: Ok(segments),
            args,
        }) => Replied::Returned {
            args: args.clone(),
            segments: segments.clone(),
        },
        Ok(Called {
            result: Err(errno),
            args,
        }) => Replied::Failed {
            args: args.clone(),
            errno: *errno,
        },
        Err(CallError::Lost) => Replied::Lost,
        Err(refused) => Replied::Refused {
            errno: refused.errno(),
        },
    }
}

fn called(replied: &Replied) -> Result<Called<&[u8]>, CallError> {
    match replied {
        Replied::Returned { args, segments } => Ok(Called {
            result: Ok(segments),
            args,
        }),
        Replied::Failed { args, errno } => Ok(Called {
            result: Err(*errno),
            args,
        }),
        Replied::Refused { errno } => Err(CallError::Refused(*errno)),
        Replied::Lost => Err(CallError::Lost),
    }
}

mod pci_config {
    use ftlproxy_wire::{PCI_CONFIG_HEADER_LEN, PciConfigHeader};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub(super) fn serialize<S: Serializer>(
        header: &PciConfigHeader,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(header.0)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PciConfigHeader, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let header = bytes.try_into().map_err(|bytes: Vec<u8>| {
            de::Error::invalid_length(bytes.len(), &&*format!("{PCI_CONFIG_HEADER_LEN} bytes"))
        })?;
        Ok(PciConfigHeader(header))
    }
}

pub struct Replay {
    snapshot: Arc<Snapshot>,
    sessions: AtomicU32,
}

impl Replay {
    #[must_use]
    pub fn new(snapshot: Snapshot) -> Replay {
        Replay {
            snapshot: Arc::new(snapshot),
            sessions: AtomicU32::new(0),
        }
    }
}

impl Executor for Replay {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(self.snapshot.identity.device())
    }

    fn open(&self, _: Events) -> Result<Box<dyn Session>, Errno> {
        let id = SessionId(self.sessions.fetch_add(1, Ordering::Relaxed) + 1);
        Ok(Box::new(ReplaySession {
            id,
            snapshot: self.snapshot.clone(),
        }))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        self.snapshot
            .calls
            .iter()
            .any(|call| called(&call.reply).is_ok())
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

struct ReplaySession {
    id: SessionId,
    snapshot: Arc<Snapshot>,
}

impl Session for ReplaySession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let SessionRequest::Call { nr, args, segments } = request else {
            return Err(CallError::Refused(Errno::ENOENT));
        };
        let call = (self.snapshot.calls.iter())
            .find(|call| call.nr == nr && call.args == args && call.segments == segments)
            .ok_or(CallError::Refused(Errno::EIO))?;
        let called = called(&call.reply)?;
        Ok(SessionReply::Executed(Executed {
            called: called.into_owned(),
            fence: None,
            banned_queue: None,
            bind_queue: None,
        }))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}
