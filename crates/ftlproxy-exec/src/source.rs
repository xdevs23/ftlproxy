// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

#[cfg(feature = "emulated")]
use ftlproxy_exec_emulated::Emulated;
use ftlproxy_exec_local::WakeSignal;
use ftlproxy_exec_snapshot::{Replay, Snapshot};
use ftlproxy_exec_transport::{Address, ParseAddressError, Remote};
use ftlproxy_executor::{Executor, InProcessExecutor};
use ftlproxy_host_driver::{HostVendorDriver, pick_vendor};
use ftlproxy_log::Log;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{OpenError, open_policed_local};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Node(PathBuf),
    Remote(Address),
    Snapshot(PathBuf),
    #[cfg(feature = "emulated")]
    Emulated(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Node,
    Vsock,
    Tcp,
    Snapshot,
    #[cfg(feature = "emulated")]
    Emulated,
}

pub struct Opened<E: ?Sized, V> {
    pub executor: Box<E>,
    pub vendor: V,
}

impl Source {
    /// # Errors
    ///
    /// Fails when the handler of `SIGUSR1` cannot be installed, the render node cannot be opened,
    /// the host service cannot be reached or gives no identity, the snapshot cannot be read, or
    /// `pick` gives no vendor.
    pub fn open<V: HostVendorDriver>(
        &self,
        pick: impl FnOnce(&[u8]) -> Option<V>,
        log: Option<Arc<Log>>,
    ) -> Result<Opened<dyn Executor, V>, OpenError> {
        let in_process = |opened: Opened<dyn InProcessExecutor, V>| Opened {
            executor: opened.executor as Box<dyn Executor>,
            vendor: opened.vendor,
        };
        match self {
            Source::Node(_) => self.open_in_process(pick, log).map(in_process),
            Source::Remote(address) => {
                let remote =
                    Remote::connect(address.clone()).map_err(|error| OpenError::Connect {
                        opened: self.clone(),
                        error,
                    })?;
                let identity = remote.identity().map_err(|errno| OpenError::Identity {
                    opened: self.clone(),
                    errno,
                })?;
                Ok(Opened {
                    vendor: self.pick_vendor(&identity.drm.name, pick)?,
                    executor: Box::new(remote),
                })
            }
            Source::Snapshot(file) => {
                let (snapshot, vendor) = self.read_snapshot(file, pick)?;
                Ok(Opened {
                    executor: Box::new(Replay::new(snapshot)),
                    vendor,
                })
            }
            #[cfg(feature = "emulated")]
            Source::Emulated(_) => self.open_in_process(pick, log).map(in_process),
        }
    }

    /// # Errors
    ///
    /// As [`Source::open`] fails, or with [`OpenError::NoDirectResidency`] for a source outside
    /// this process.
    pub fn open_in_process<V: HostVendorDriver>(
        &self,
        pick: impl FnOnce(&[u8]) -> Option<V>,
        log: Option<Arc<Log>>,
    ) -> Result<Opened<dyn InProcessExecutor, V>, OpenError> {
        match self {
            Source::Node(render) => {
                let wake = WakeSignal::install().map_err(OpenError::InstallWake)?;
                let executor =
                    open_policed_local(render.clone(), wake, log, pick).map_err(|error| {
                        OpenError::OpenNode {
                            opened: self.clone(),
                            error,
                        }
                    })?;
                Ok(Opened {
                    vendor: executor.vendor(),
                    executor: Box::new(executor),
                })
            }
            #[cfg(feature = "emulated")]
            Source::Emulated(file) => {
                let (snapshot, vendor) = self.read_snapshot(file, pick)?;
                Ok(Opened {
                    executor: Box::new(Emulated::new(
                        vendor,
                        snapshot,
                        ftlproxy_host_driver::page_size(),
                    )),
                    vendor,
                })
            }
            Source::Remote(_) | Source::Snapshot(_) => {
                Err(OpenError::NoDirectResidency(self.clone()))
            }
        }
    }

    fn read_snapshot<V>(
        &self,
        file: &Path,
        pick: impl FnOnce(&[u8]) -> Option<V>,
    ) -> Result<(Snapshot, V), OpenError> {
        let snapshot = Snapshot::read(file).map_err(|error| OpenError::ReadSnapshot {
            opened: self.clone(),
            error,
        })?;
        let vendor = self.pick_vendor(snapshot.identity.drm.name.as_bytes(), pick)?;
        Ok((snapshot, vendor))
    }

    fn pick_vendor<V>(
        &self,
        name: &[u8],
        pick: impl FnOnce(&[u8]) -> Option<V>,
    ) -> Result<V, OpenError> {
        pick_vendor(name, pick).map_err(|error| OpenError::PickVendor {
            opened: self.clone(),
            error,
        })
    }

    #[must_use]
    pub fn kind(&self) -> SourceKind {
        match self {
            Source::Node(_) => SourceKind::Node,
            Source::Remote(Address::Vsock { .. }) => SourceKind::Vsock,
            Source::Remote(Address::Tcp(_)) => SourceKind::Tcp,
            Source::Snapshot(_) => SourceKind::Snapshot,
            #[cfg(feature = "emulated")]
            Source::Emulated(_) => SourceKind::Emulated,
        }
    }

    #[must_use]
    pub fn file(&self) -> Option<&Path> {
        match self {
            Source::Node(_) | Source::Remote(_) => None,
            Source::Snapshot(file) => Some(file),
            #[cfg(feature = "emulated")]
            Source::Emulated(file) => Some(file),
        }
    }

    /// # Errors
    ///
    /// Fails when `map` fails.
    pub fn map_file<E>(&self, map: impl FnOnce(&Path) -> Result<PathBuf, E>) -> Result<Source, E> {
        Ok(match self {
            Source::Node(_) | Source::Remote(_) => self.clone(),
            Source::Snapshot(file) => Source::Snapshot(map(file)?),
            #[cfg(feature = "emulated")]
            Source::Emulated(file) => Source::Emulated(map(file)?),
        })
    }

    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, Source::Remote(_))
    }

    #[must_use]
    pub fn is_emulated(&self) -> bool {
        #[cfg(feature = "emulated")]
        return matches!(self, Source::Emulated(_));
        #[cfg(not(feature = "emulated"))]
        false
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SourceKind::Node => "node",
            SourceKind::Vsock => "vsock",
            SourceKind::Tcp => "tcp",
            SourceKind::Snapshot => "snapshot",
            #[cfg(feature = "emulated")]
            SourceKind::Emulated => "emulated",
        })
    }
}

impl FromStr for Source {
    type Err = ParseAddressError;

    fn from_str(text: &str) -> Result<Source, ParseAddressError> {
        let kind = |kind: SourceKind| text.strip_prefix(&format!("{kind}:"));
        #[cfg(feature = "emulated")]
        if let Some(file) = kind(SourceKind::Emulated) {
            return Ok(Source::Emulated(file.into()));
        }
        if let Some(render) = kind(SourceKind::Node) {
            Ok(Source::Node(render.into()))
        } else if let Some(file) = kind(SourceKind::Snapshot) {
            Ok(Source::Snapshot(file.into()))
        } else {
            text.parse().map(Source::Remote)
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Node(render) => write!(f, "{}:{}", self.kind(), render.display()),
            Source::Remote(address) => address.fmt(f),
            Source::Snapshot(file) => write!(f, "{}:{}", self.kind(), file.display()),
            #[cfg(feature = "emulated")]
            Source::Emulated(file) => write!(f, "{}:{}", self.kind(), file.display()),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Source, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}
