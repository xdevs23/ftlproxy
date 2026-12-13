// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, fchmod, lstat};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with,
};

pub(crate) struct DisplaySocketGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for DisplaySocketGuard {
    fn drop(&mut self) {
        let current = match lstat(&self.path) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => return,
            Err(error) => {
                eprintln!(
                    "ftlproxy-relay: cannot stat display socket {}: {error}",
                    self.path.display()
                );
                return;
            }
        };
        if current.st_dev != self.dev || current.st_ino != self.ino {
            return;
        }
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "ftlproxy-relay: cannot unlink display socket {}: {error}",
                self.path.display()
            ),
        }
    }
}

/// Binds a fresh `AF_UNIX` `SOCK_SEQPACKET` listening socket at `path` with mode `0600` applied
/// atomically via `fchmod` before `bind`, returning the listener and an RAII guard that unlinks
/// `path` on drop only if the path still refers to the same `(st_dev, st_ino)`.
pub(crate) fn bind_display_socket(path: &Path) -> io::Result<(OwnedFd, DisplaySocketGuard)> {
    let addr = SocketAddrUnix::new(path)?;
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?;
    fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
    bind(&socket, &addr)?;
    let bound = lstat(path)?;
    let guard = DisplaySocketGuard {
        path: path.to_owned(),
        dev: bound.st_dev,
        ino: bound.st_ino,
    };
    listen(&socket, -1)?;
    Ok((socket, guard))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use clap::Parser;
    use rustix::net::sockopt::{socket_acceptconn, socket_domain, socket_type};

    use super::*;
    use crate::Options;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        options: Options,
    }

    #[test]
    fn bound_display_socket_is_mode_0600_seqpacket_and_unlinks_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.sock");
        let (socket, guard) = bind_display_socket(&path).unwrap();
        assert_eq!(socket_domain(&socket).unwrap(), AddressFamily::UNIX);
        assert_eq!(socket_type(&socket).unwrap(), SocketType::SEQPACKET);
        assert!(socket_acceptconn(&socket).unwrap());
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(guard);
        assert!(!path.exists(), "socket path should be unlinked on drop");
    }

    #[test]
    fn guard_does_not_unlink_replaced_socket_inode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.sock");
        let (socket, guard) = bind_display_socket(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement").unwrap();
        drop(guard);
        drop(socket);
        assert!(
            path.exists(),
            "a replacement file at the same path must not be unlinked"
        );
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    fn cli_accepts_display_options_and_rejects_conflicts() {
        let parsed = Cli::try_parse_from([
            "ftlproxy-relay",
            "--executor",
            "snapshot:/tmp/s.json",
            "--display-export-fd",
            "5",
            "--display-max-exports",
            "16",
            "--display-max-bytes",
            "1048576",
        ]);
        assert!(parsed.is_ok(), "{:?}", parsed.err());

        let conflict = Cli::try_parse_from([
            "ftlproxy-relay",
            "--executor",
            "snapshot:/tmp/s.json",
            "--display-export-fd",
            "5",
            "--display-export-socket",
            "/tmp/display.sock",
        ]);
        assert!(conflict.is_err(), "fd and socket must conflict");

        let orphan_cap = Cli::try_parse_from([
            "ftlproxy-relay",
            "--executor",
            "snapshot:/tmp/s.json",
            "--display-max-exports",
            "16",
        ])
        .unwrap();
        let err = crate::open_display::<std::convert::Infallible>(&orphan_cap.options, None)
            .err()
            .unwrap();
        assert!(
            matches!(
                err,
                crate::relay_error::RelayError::DisplayLimitsWithoutListener
            ),
            "{err:?}"
        );

        let dir = tempfile::tempdir().unwrap();
        let (inherited, _guard) = bind_display_socket(&dir.path().join("inherited.sock")).unwrap();
        let with_inherited =
            crate::open_display::<std::convert::Infallible>(&orphan_cap.options, Some(inherited));
        assert!(
            matches!(with_inherited, Ok((Some(_), None))),
            "display caps must work with an inherited display listener"
        );

        let (inherited2, _guard2) =
            bind_display_socket(&dir.path().join("inherited2.sock")).unwrap();
        let cli_fd = Cli::try_parse_from([
            "ftlproxy-relay",
            "--executor",
            "snapshot:/tmp/s.json",
            "--display-export-fd",
            "5",
        ])
        .unwrap();
        let conflict_err =
            crate::open_display::<std::convert::Infallible>(&cli_fd.options, Some(inherited2))
                .err()
                .unwrap();
        assert!(
            matches!(
                conflict_err,
                crate::relay_error::RelayError::DisplayListenerConflict
            ),
            "{conflict_err:?}"
        );
    }
}
