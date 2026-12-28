// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_host_driver::character::CharacterFileUnknown;
use ftlproxy_qemu::SocketPathError;
use ftlproxy_render_nodes::{RenderNodeRefused, RenderNodeUnchosen};
use ftlproxy_report::NextStep;
use nix::errno::Errno;

use crate::relay::RELAY_VARIABLE;
use crate::render_node::{RenderNodeUnopenable, next_step_to_give};
use crate::transient_units::{
    BUSCTL, JOURNALCTL, PKCHECK, SYSTEMD_RUN, ScopePermission, scope_unit, service_unit,
    socket_unit,
};
use crate::vm_name::VmName;

#[derive(Debug)]
pub(crate) enum LaunchError {
    RenderNodeUnchosen(RenderNodeUnchosen),
    RenderNodeRefused(RenderNodeRefused),
    RenderNodeUnopenable(RenderNodeUnopenable),
    RenderNodeDriverUnread {
        path: PathBuf,
        error: io::Error,
    },
    RenderNodeVersionUnread {
        path: PathBuf,
        error: io::Error,
    },
    RenderNodeDriverUnserved {
        path: PathBuf,
        error: UnservedDriver,
    },
    CharacterFileUnknown {
        render_node: PathBuf,
        error: CharacterFileUnknown,
    },
    RelayUnset,
    OpenRelay {
        relay: PathBuf,
        error: io::Error,
    },
    RunSystemd {
        program: &'static str,
        error: io::Error,
    },
    ScopeRefused {
        vm: VmName,
        status: ExitStatus,
        permission: ScopePermission,
    },
    UnitsRefused {
        vm: VmName,
        status: ExitStatus,
    },
    DisplaySocketPath {
        vm: VmName,
        error: SocketPathError,
    },
    WriteConfigFile(io::Error),
    WriteDisplaySocket(io::Error),
    WriteRenderNode(io::Error),
    RunRelay {
        relay: PathBuf,
        error: io::Error,
    },
    BlockSigterm(Errno),
    WaitForSigterm(Errno),
    ScopeStopped {
        vm: VmName,
        journal: SocketJournal,
    },
}

#[derive(Debug)]
pub(crate) enum SocketJournal {
    Printed,
    Refused(ExitStatus),
    NotStarted(io::Error),
}

impl From<io::Result<ExitStatus>> for SocketJournal {
    fn from(journalctl: io::Result<ExitStatus>) -> SocketJournal {
        match journalctl {
            Ok(status) if status.success() => SocketJournal::Printed,
            Ok(status) => SocketJournal::Refused(status),
            Err(error) => SocketJournal::NotStarted(error),
        }
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::RenderNodeUnchosen(_) => {
                f.write_str("the launcher cannot choose the render node that the relay runs on")
            }
            LaunchError::RenderNodeRefused(_) => f.write_str(
                "the launcher cannot run the relay on the render node given with --render-node",
            ),
            LaunchError::RenderNodeUnopenable(_) => {
                f.write_str("the relay cannot open its render node as this user")
            }
            LaunchError::RenderNodeDriverUnread { path, .. } => write!(
                f,
                "cannot read which driver of the kernel binds the GPU of {}",
                path.display()
            ),
            LaunchError::RenderNodeVersionUnread { path, .. } => {
                write!(f, "cannot read the DRM driver name of {}", path.display())
            }
            LaunchError::RenderNodeDriverUnserved { path, .. } => {
                write!(f, "ftlproxy does not support the GPU at {}", path.display())
            }
            LaunchError::CharacterFileUnknown { render_node, .. } => write!(
                f,
                "the launcher cannot learn which device files of its vendor belong to the GPU at \
                 {}",
                render_node.display()
            ),
            LaunchError::RelayUnset => {
                write!(f, "{RELAY_VARIABLE} must be the path of ftlproxy-relay")
            }
            LaunchError::OpenRelay { relay, .. } => write!(
                f,
                "the relay {} that {RELAY_VARIABLE} names cannot be opened",
                relay.display()
            ),
            LaunchError::RunSystemd { program, .. } => write!(f, "{program} does not start"),
            LaunchError::ScopeRefused {
                vm,
                status,
                permission,
            } => write_scope_refused(f, vm, *status, permission),
            LaunchError::UnitsRefused { vm, status } => write!(
                f,
                "{SYSTEMD_RUN} started no socket for the VM {vm} ({status}), for the reason it \
                 reported above"
            ),
            LaunchError::DisplaySocketPath { vm, .. } => write!(
                f,
                "the VM name {vm} gives its display export socket a path longer than the address \
                 of a unix socket holds"
            ),
            LaunchError::WriteConfigFile(_) => {
                f.write_str("the -readconfig file of the VM cannot be written to standard output")
            }
            LaunchError::WriteDisplaySocket(_) => f.write_str(
                "the path of the display export socket cannot be written to standard output",
            ),
            LaunchError::WriteRenderNode(_) => {
                f.write_str("the path of the render node cannot be written to standard output")
            }
            LaunchError::RunRelay { relay, .. } => {
                write!(f, "the relay {} does not start", relay.display())
            }
            LaunchError::BlockSigterm(_) => f.write_str(
                "the launcher cannot block SIGTERM, which systemd sends it once its scope stops, \
                 so it cannot wait for SIGTERM and would end without saying why",
            ),
            LaunchError::WaitForSigterm(_) => f.write_str(
                "the launcher cannot wait for SIGTERM, which systemd sends it once its scope \
                 stops, so it would end without saying why",
            ),
            LaunchError::ScopeStopped { vm, journal } => write_scope_stopped(f, vm, journal),
        }
    }
}

impl NextStep for LaunchError {
    fn next_step(&self) -> &'static str {
        match self {
            LaunchError::RenderNodeUnchosen(RenderNodeUnchosen::Unlisted { .. }) => {
                "run the launcher as a user that may read the directory shown in the error and \
                 the entries of /sys/dev/char"
            }
            LaunchError::RenderNodeUnchosen(RenderNodeUnchosen::NoNode(_)) => {
                "check that the kernel driver for the GPU is loaded"
            }
            LaunchError::RenderNodeUnchosen(RenderNodeUnchosen::SeveralNodes(_)) => {
                "run the launcher again with --render-node set to one of them"
            }
            LaunchError::RenderNodeRefused(refused) => next_step_to_give(refused),
            LaunchError::RenderNodeUnopenable(_) => {
                "add this user to the group that owns the render node, and log in again"
            }
            LaunchError::RenderNodeDriverUnread { .. } => {
                "check that sysfs is mounted at /sys and that this user can read it"
            }
            LaunchError::RenderNodeVersionUnread { .. } => {
                "check that the render node belongs to a working DRM driver"
            }
            LaunchError::RenderNodeDriverUnserved { .. } => {
                "run the launcher with --render-node set to a GPU whose driver ftlproxy supports"
            }
            LaunchError::CharacterFileUnknown { error, .. } => error.next_step(),
            LaunchError::RelayUnset => "run the launcher from its Nix package, which sets it",
            LaunchError::OpenRelay { .. } | LaunchError::RunRelay { .. } => {
                "run the launcher from its Nix package, which sets it to the relay that it built"
            }
            LaunchError::RunSystemd { .. } => {
                "put the program of the running systemd in the PATH of the launcher"
            }
            LaunchError::ScopeRefused { permission, .. } => match permission {
                ScopePermission::Granted => {
                    "if another launcher serves the VM already, end it, or stop its scope with \
                     `systemctl stop` and run this launcher again"
                }
                ScopePermission::NeedsAuthentication => {
                    "run this launcher as root, such as through sudo"
                }
                ScopePermission::Denied => {
                    "run this launcher as a user that polkit lets start units, such as root"
                }
                ScopePermission::Untold(_) | ScopePermission::NotChecked(_) => {
                    "act on the reasons reported above and run this launcher again"
                }
            },
            LaunchError::UnitsRefused { .. } => {
                "run the launcher again once the reason reported above is gone: ending the \
                 launcher unloaded what the failed start left of the units"
            }
            LaunchError::DisplaySocketPath { .. } => {
                "run the launcher again with a shorter VM name"
            }
            LaunchError::WriteConfigFile(_)
            | LaunchError::WriteDisplaySocket(_)
            | LaunchError::WriteRenderNode(_) => {
                "run the launcher again with standard output going to a file or a terminal"
            }
            LaunchError::BlockSigterm(_) | LaunchError::WaitForSigterm(_) => {
                "report this defect of the launcher together with the error of the operating system"
            }
            LaunchError::ScopeStopped {
                journal: SocketJournal::Printed,
                ..
            } => {
                "read the journal of the socket above: it shows whether the socket stopped with the \
                 scope or on its own, such as after its relay failed too often in a row, whose \
                 errors `journalctl -u` shows for the service"
            }
            LaunchError::ScopeStopped {
                journal: SocketJournal::Refused(_) | SocketJournal::NotStarted(_),
                ..
            } => {
                "`journalctl -u` shows whether the socket stopped with the scope or on its own, and \
                 the errors of its relay for the service"
            }
        }
    }
}

impl Error for LaunchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            LaunchError::RelayUnset
            | LaunchError::ScopeRefused {
                permission:
                    ScopePermission::Granted
                    | ScopePermission::NeedsAuthentication
                    | ScopePermission::Denied
                    | ScopePermission::Untold(_),
                ..
            }
            | LaunchError::UnitsRefused { .. }
            | LaunchError::ScopeStopped {
                journal: SocketJournal::Printed | SocketJournal::Refused(_),
                ..
            } => None,
            LaunchError::OpenRelay { error, .. }
            | LaunchError::RunSystemd { error, .. }
            | LaunchError::WriteConfigFile(error)
            | LaunchError::WriteDisplaySocket(error)
            | LaunchError::WriteRenderNode(error)
            | LaunchError::RenderNodeVersionUnread { error, .. }
            | LaunchError::RenderNodeDriverUnread { error, .. }
            | LaunchError::RunRelay { error, .. }
            | LaunchError::ScopeRefused {
                permission: ScopePermission::NotChecked(error),
                ..
            }
            | LaunchError::ScopeStopped {
                journal: SocketJournal::NotStarted(error),
                ..
            } => Some(error),
            LaunchError::BlockSigterm(error) | LaunchError::WaitForSigterm(error) => Some(error),
            LaunchError::RenderNodeUnchosen(error) => Some(error),
            LaunchError::RenderNodeRefused(error) => Some(error),
            LaunchError::RenderNodeUnopenable(error) => Some(error),
            LaunchError::RenderNodeDriverUnserved { error, .. } => Some(error),
            LaunchError::CharacterFileUnknown { error, .. } => Some(error),
            LaunchError::DisplaySocketPath { error, .. } => Some(error),
        }
    }
}

fn write_scope_refused(
    f: &mut fmt::Formatter<'_>,
    vm: &VmName,
    status: ExitStatus,
    permission: &ScopePermission,
) -> fmt::Result {
    let scope = scope_unit(vm);
    write!(f, "{BUSCTL} created no scope {scope} ({status})")?;
    match permission {
        ScopePermission::Granted => f.write_str(
            ", for the reason it reported above, although polkit lets this user start units",
        ),
        ScopePermission::NeedsAuthentication => write!(
            f,
            ": polkit lets this user start units of systemd only after authentication, which \
             {BUSCTL} does not ask for"
        ),
        ScopePermission::Denied => {
            f.write_str(": polkit does not let this user start units of systemd")
        }
        ScopePermission::Untold(pkcheck_status) => write!(
            f,
            ", for the reason it reported above, and {PKCHECK} did not tell whether polkit lets \
             this user start units ({pkcheck_status}), for the reason it reported above"
        ),
        ScopePermission::NotChecked(_) => write!(
            f,
            ", for the reason it reported above, and {PKCHECK} does not start to tell whether \
             polkit lets this user start units"
        ),
    }
}

fn write_scope_stopped(
    f: &mut fmt::Formatter<'_>,
    vm: &VmName,
    journal: &SocketJournal,
) -> fmt::Result {
    write!(
        f,
        "the launcher got SIGTERM, such as from systemd once {scope} stopped, and stops serving \
         the VM {vm}, whose socket is {socket} and whose relay runs in {service}",
        scope = scope_unit(vm),
        socket = socket_unit(vm),
        service = service_unit(vm),
    )?;
    match journal {
        SocketJournal::Printed => Ok(()),
        SocketJournal::Refused(status) => write!(
            f,
            ", but {JOURNALCTL} did not print the journal of its socket ({status}), for the \
             reason it reported above"
        ),
        SocketJournal::NotStarted(_) => write!(
            f,
            ", but {JOURNALCTL} does not start to print the journal of its socket"
        ),
    }
}
