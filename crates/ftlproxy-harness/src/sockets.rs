// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::{Path, PathBuf};
use std::{fmt, io};

use ftlproxy_qemu::{QemuId, QemuIdUnfit, SocketPath, SocketPathError, UnfitConfigValue};
use ftlproxy_report::NextStep;
use tempfile::TempDir;

use crate::next_step::{
    NAMED_DIR_WRITABLE, SOCKET_PATH_PLAIN, SOCKET_PATH_SHORTER, TEMPORARY_DIR_WRITABLE,
};

// The names of the directory and the sockets are short, so that a socket path fits the address of a
// unix socket in as deep a directory as possible.
const SOCKET_DIR: &str = "s";

pub(crate) struct SocketPaths {
    pub(crate) device: SocketPath,
    pub(crate) delayed_calls: SocketPath,
    pub(crate) hello_releases: SocketPath,
    pub(crate) qemu_listens: MonitorSocket,
    pub(crate) qemu_connects: MonitorSocket,
}

pub(crate) struct MonitorSocket {
    pub(crate) id: QemuId<'static>,
    pub(crate) socket: SocketPath,
}

const QEMU_LISTENS_ID: QemuId<'static> = monitor_id("q");

const QEMU_CONNECTS_ID: QemuId<'static> = monitor_id("w");

const fn monitor_id(name: &'static str) -> QemuId<'static> {
    match QemuId::new(name) {
        Ok(id) => id,
        Err(QemuIdUnfit) => panic!("the name of a monitor does not have the form of a QEMU id"),
    }
}

impl SocketPaths {
    fn in_parent(parent: &Path) -> Result<SocketPaths, SocketPathUnfit> {
        let dir = parent.join(SOCKET_DIR);
        let socket = |name: &str| {
            SocketPath::new(dir.join(name)).map_err(|source| SocketPathUnfit {
                parent: parent.to_owned(),
                source,
            })
        };
        let monitor =
            |id: QemuId<'static>| socket(id.as_str()).map(|socket| MonitorSocket { id, socket });
        Ok(SocketPaths {
            device: socket("d")?,
            delayed_calls: socket("c")?,
            hello_releases: socket("h")?,
            qemu_listens: monitor(QEMU_LISTENS_ID)?,
            qemu_connects: monitor(QEMU_CONNECTS_ID)?,
        })
    }

    pub(crate) fn check_fit_in(parent: &Path) -> Result<(), SocketPathUnfit> {
        SocketPaths::in_parent(parent).map(drop)
    }
}

pub(crate) struct RunSockets {
    pub(crate) paths: SocketPaths,
    _dir: TempDir,
}

impl RunSockets {
    pub(crate) fn create_in(parent: &Path) -> Result<RunSockets, RunSocketsError> {
        let paths = SocketPaths::in_parent(parent).map_err(RunSocketsError::PathUnfit)?;
        let dir = (tempfile::Builder::new().prefix(SOCKET_DIR).rand_bytes(0))
            .tempdir_in(parent)
            .map_err(|source| RunSocketsError::DirUncreatable {
                parent: parent.to_owned(),
                source,
            })?;
        Ok(RunSockets { paths, _dir: dir })
    }
}

pub(crate) fn create_temporary_parent() -> Result<TempDir, RunSocketsError> {
    (tempfile::Builder::new().prefix("ftlproxy-").tempdir())
        .map_err(RunSocketsError::TemporaryParentUncreatable)
}

#[derive(Debug)]
pub(crate) enum RunSocketsError {
    TemporaryParentUncreatable(io::Error),
    DirUncreatable { parent: PathBuf, source: io::Error },
    PathUnfit(SocketPathUnfit),
}

impl fmt::Display for RunSocketsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunSocketsError::TemporaryParentUncreatable(_) => f.write_str(
                "cannot create the directory of the sockets of the runs in the temporary directory",
            ),
            RunSocketsError::DirUncreatable { parent, .. } => write!(
                f,
                "cannot create the directory of the sockets of the run in {}",
                parent.display()
            ),
            RunSocketsError::PathUnfit(_) => f.write_str("cannot place the sockets of the run"),
        }
    }
}

impl Error for RunSocketsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RunSocketsError::TemporaryParentUncreatable(source)
            | RunSocketsError::DirUncreatable { source, .. } => Some(source),
            RunSocketsError::PathUnfit(unfit) => Some(unfit),
        }
    }
}

impl NextStep for RunSocketsError {
    fn next_step(&self) -> &'static str {
        match self {
            RunSocketsError::TemporaryParentUncreatable(_) => TEMPORARY_DIR_WRITABLE,
            RunSocketsError::DirUncreatable { .. } => NAMED_DIR_WRITABLE,
            RunSocketsError::PathUnfit(unfit) => unfit.next_step(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SocketPathUnfit {
    parent: PathBuf,
    source: SocketPathError,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UnfitReason {
    TooLong,
    Characters,
}

impl SocketPathUnfit {
    pub(crate) fn reason(&self) -> UnfitReason {
        match self.source {
            SocketPathError::TooLongForSocketAddress { .. }
            | SocketPathError::Unfit {
                unfit: UnfitConfigValue::TooLong { .. },
                ..
            } => UnfitReason::TooLong,
            SocketPathError::Empty | SocketPathError::Unfit { .. } => UnfitReason::Characters,
        }
    }
}

impl fmt::Display for SocketPathUnfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a socket of a run in {} has a path that does not fit",
            self.parent.display()
        )
    }
}

impl Error for SocketPathUnfit {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

impl NextStep for SocketPathUnfit {
    fn next_step(&self) -> &'static str {
        match self.reason() {
            UnfitReason::TooLong => SOCKET_PATH_SHORTER,
            UnfitReason::Characters => SOCKET_PATH_PLAIN,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn the_sockets_of_a_run_fit_a_socket_address_and_go_with_the_run() {
        let parent = tempfile::tempdir().unwrap();
        let planned = SocketPaths::in_parent(parent.path()).unwrap();
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
        let sockets = RunSockets::create_in(parent.path()).unwrap();
        assert_eq!(sockets.paths.device, planned.device);
        let dir = sockets.paths.device.path().parent().unwrap().to_owned();
        assert_eq!(dir.parent(), Some(parent.path()));
        assert!(dir.is_dir());
        drop(sockets);
        assert!(!dir.exists());
        let deep = parent.path().join("d".repeat(100));
        fs::create_dir(&deep).unwrap();
        let unfit = RunSockets::create_in(&deep).err();
        assert!(
            matches!(
                &unfit,
                Some(RunSocketsError::PathUnfit(SocketPathUnfit {
                    source: SocketPathError::TooLongForSocketAddress { .. },
                    ..
                }))
            ),
            "{unfit:?}"
        );
        assert_eq!(unfit.unwrap().next_step(), SOCKET_PATH_SHORTER);
        assert_eq!(fs::read_dir(&deep).unwrap().count(), 0);
        let quoted = parent.path().join("a\"b");
        let unfit = SocketPaths::check_fit_in(&quoted).unwrap_err();
        assert_eq!(unfit.reason(), UnfitReason::Characters);
        assert_eq!(unfit.next_step(), SOCKET_PATH_PLAIN);
    }

    #[test]
    fn the_two_monitors_of_a_run_have_ids_of_their_own() {
        let paths = SocketPaths::in_parent(Path::new("/runs")).unwrap();
        assert_ne!(paths.qemu_listens.id, paths.qemu_connects.id);
    }
}
