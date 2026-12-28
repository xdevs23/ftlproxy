// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use ftlproxy_qemu::SocketPath;

use crate::render_node::RenderNode;
use crate::vm_name::VmName;

mod host_changes;

pub(crate) use host_changes::HostChanges;

pub(crate) const BUSCTL: &str = "busctl";

pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

pub(crate) const JOURNALCTL: &str = "journalctl";

pub(crate) const PKCHECK: &str = "pkcheck";

pub(crate) fn manage_units_check_arguments(launcher: u32) -> [String; 4] {
    [
        "--action-id".to_owned(),
        "org.freedesktop.systemd1.manage-units".to_owned(),
        "--process".to_owned(),
        launcher.to_string(),
    ]
}

// The exit statuses of `pkcheck(1)` of polkit 127, checked on 2026-11-24:
// <https://github.com/polkit-org/polkit/blob/127/docs/man/pkcheck.xml>
#[derive(Debug)]
pub(crate) enum ScopePermission {
    Granted,
    NeedsAuthentication,
    Denied,
    Untold(ExitStatus),
    NotChecked(io::Error),
}

impl From<io::Result<ExitStatus>> for ScopePermission {
    fn from(pkcheck: io::Result<ExitStatus>) -> ScopePermission {
        match pkcheck {
            Ok(status) => match status.code() {
                Some(0) => ScopePermission::Granted,
                Some(1) => ScopePermission::Denied,
                Some(2) => ScopePermission::NeedsAuthentication,
                _ => ScopePermission::Untold(status),
            },
            Err(error) => ScopePermission::NotChecked(error),
        }
    }
}

fn unit_stem(vm: &VmName) -> String {
    format!("ftlproxy-relay-{vm}")
}

pub(crate) fn scope_unit(vm: &VmName) -> String {
    format!("{}.scope", unit_stem(vm))
}

pub(crate) fn service_unit(vm: &VmName) -> String {
    format!("{}.service", unit_stem(vm))
}

pub(crate) fn socket_unit(vm: &VmName) -> String {
    format!("{}.socket", unit_stem(vm))
}

pub(crate) fn socket_journal_arguments(vm: &VmName) -> [String; 3] {
    [
        format!("--unit={}", socket_unit(vm)),
        "--invocation=0".to_owned(),
        "--no-pager".to_owned(),
    ]
}

pub(crate) struct ServedVm<'a> {
    pub(crate) vm: &'a VmName,
    pub(crate) qemu_group: &'a str,
    pub(crate) display_socket: Option<&'a SocketPath>,
    pub(crate) render_node: &'a RenderNode,
    pub(crate) character_files: &'a [PathBuf],
    pub(crate) relay_command: Vec<OsString>,
}

impl ServedVm<'_> {
    pub(crate) fn scope_arguments(&self, launcher: u32) -> Vec<String> {
        let properties = [
            ScopeProperty::Process(launcher),
            ScopeProperty::CollectInactiveOrFailed,
            ScopeProperty::Description(self.description()),
        ];
        [
            "call",
            "--quiet",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "StartTransientUnit",
            "ssa(sv)a(sa(sv))",
        ]
        .map(String::from)
        .into_iter()
        .chain([
            scope_unit(self.vm),
            "fail".to_owned(),
            properties.len().to_string(),
        ])
        .chain(properties.iter().flat_map(ScopeProperty::busctl_arguments))
        .chain([NO_AUXILIARY_UNITS.to_owned()])
        .collect()
    }

    pub(crate) fn units_arguments(&self) -> Vec<OsString> {
        let scope = scope_unit(self.vm);
        let mut socket = vec![
            Property::BindsTo(&scope),
            Property::After(&scope),
            Property::PropagatesStopTo(&scope),
            Property::ListenStream(self.vm.socket()),
        ];
        if let Some(display_socket) = self.display_socket {
            socket.push(Property::ListenSequentialPacket(display_socket));
        }
        socket.extend([
            Property::SocketMode(SOCKET_MODE),
            Property::SocketGroup(self.qemu_group),
            Property::RemoveOnStop(true),
        ]);
        let standard_input = if self.display_socket.is_some() {
            Property::StandardInputNull
        } else {
            Property::StandardInputFromSocket
        };
        let service = [
            standard_input,
            Property::StandardOutputToJournal,
            Property::StandardErrorToJournal,
        ]
        .into_iter()
        .chain(self.sandbox().properties());
        [
            format!("--unit={}", unit_stem(self.vm)),
            format!("--description={}", self.description()),
            "--collect".to_owned(),
        ]
        .into_iter()
        .chain(
            socket
                .into_iter()
                .map(|property| format!("--socket-property={property}")),
        )
        .chain(service.map(|property| format!("--property={property}")))
        .map(OsString::from)
        .chain([OsString::from("--")])
        .chain(self.relay_command.iter().cloned())
        .collect()
    }

    fn sandbox(&self) -> RelaySandbox<'_> {
        RelaySandbox {
            service: service_unit(self.vm),
            render_node: self.render_node,
            character_files: self.character_files,
        }
    }

    fn description(&self) -> String {
        format!("ftlproxy relay of the VM {}", self.vm)
    }
}

const SOCKET_MODE: u32 = 0o660;

struct RelaySandbox<'a> {
    // systemd names the dynamic user after the service (`DynamicUser=` in systemd.exec(5) of
    // systemd v262, checked on 2026-11-24):
    // <https://github.com/systemd/systemd/blob/v262/man/systemd.exec.xml>
    service: String,
    render_node: &'a RenderNode,
    character_files: &'a [PathBuf],
}

impl<'a> RelaySandbox<'a> {
    fn properties(self) -> impl Iterator<Item = Property<'a>> {
        let device_files = iter::once(self.render_node.path())
            .chain(self.character_files.iter().map(PathBuf::as_path));
        [
            Property::DynamicUser(true),
            Property::SupplementaryGroups(self.render_node.group()),
            Property::ClosedDevicePolicy,
        ]
        .into_iter()
        .chain(device_files.map(Property::DeviceAllowReadWrite))
        .chain([
            Property::StrictProtectSystem,
            Property::ProtectHome(true),
            Property::NoNewPrivileges(true),
            Property::UnixSocketsOnly,
            Property::PrivateNetwork(true),
        ])
    }
}

// The standard pseudo-devices are those that `DevicePolicy=closed` allows, in
// systemd.resource-control(5) of systemd v262, checked on 2026-11-24:
// <https://github.com/systemd/systemd/blob/v262/man/systemd.resource-control.xml>
impl fmt::Display for RelaySandbox<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "The relay runs as a user that systemd names after {service}, creates for the relay \
             and removes once it ends, in the group with the id {group}, which owns \
             {render_node}. It may open {render_node}",
            service = self.service,
            group = self.render_node.group(),
            render_node = self.render_node.path().display(),
        )?;
        for file in self.character_files {
            write!(f, ", {}", file.display())?;
        }
        f.write_str(
            " and the standard pseudo-devices, such as /dev/null and /dev/urandom, sees the system \
             read-only and without home directories, cannot gain privileges, and uses only unix \
             sockets, without a network",
        )
    }
}

const NO_AUXILIARY_UNITS: &str = "0";

enum ScopeProperty {
    Process(u32),
    CollectInactiveOrFailed,
    Description(String),
}

impl ScopeProperty {
    fn busctl_arguments(&self) -> Vec<String> {
        let texts = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect();
        match self {
            ScopeProperty::Process(pid) => texts(&["PIDs", "au", "1", &pid.to_string()]),
            ScopeProperty::CollectInactiveOrFailed => {
                texts(&["CollectMode", "s", "inactive-or-failed"])
            }
            ScopeProperty::Description(description) => texts(&["Description", "s", description]),
        }
    }
}

enum Property<'a> {
    BindsTo(&'a str),
    After(&'a str),
    PropagatesStopTo(&'a str),
    ListenStream(&'a SocketPath),
    ListenSequentialPacket(&'a SocketPath),
    SocketMode(u32),
    SocketGroup(&'a str),
    RemoveOnStop(bool),
    StandardInputFromSocket,
    StandardInputNull,
    StandardOutputToJournal,
    StandardErrorToJournal,
    DynamicUser(bool),
    SupplementaryGroups(u32),
    ClosedDevicePolicy,
    DeviceAllowReadWrite(&'a Path),
    StrictProtectSystem,
    ProtectHome(bool),
    NoNewPrivileges(bool),
    UnixSocketsOnly,
    PrivateNetwork(bool),
}

impl fmt::Display for Property<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let yes_or_no = |value: bool| if value { "yes" } else { "no" };
        match self {
            Property::BindsTo(unit) => write!(f, "BindsTo={unit}"),
            Property::After(unit) => write!(f, "After={unit}"),
            Property::PropagatesStopTo(unit) => write!(f, "PropagatesStopTo={unit}"),
            Property::ListenStream(socket) => {
                write!(f, "ListenStream={}", socket.path().display())
            }
            Property::ListenSequentialPacket(socket) => {
                write!(f, "ListenSequentialPacket={}", socket.path().display())
            }
            Property::SocketMode(mode) => write!(f, "SocketMode={mode:04o}"),
            Property::SocketGroup(group) => write!(f, "SocketGroup={group}"),
            Property::RemoveOnStop(remove) => write!(f, "RemoveOnStop={}", yes_or_no(*remove)),
            Property::StandardInputFromSocket => f.write_str("StandardInput=socket"),
            Property::StandardInputNull => f.write_str("StandardInput=null"),
            Property::StandardOutputToJournal => f.write_str("StandardOutput=journal"),
            Property::StandardErrorToJournal => f.write_str("StandardError=journal"),
            Property::DynamicUser(dynamic) => write!(f, "DynamicUser={}", yes_or_no(*dynamic)),
            Property::SupplementaryGroups(group) => write!(f, "SupplementaryGroups={group}"),
            Property::ClosedDevicePolicy => f.write_str("DevicePolicy=closed"),
            Property::DeviceAllowReadWrite(file) => write!(f, "DeviceAllow={} rw", file.display()),
            Property::StrictProtectSystem => f.write_str("ProtectSystem=strict"),
            Property::ProtectHome(protect) => write!(f, "ProtectHome={}", yes_or_no(*protect)),
            Property::NoNewPrivileges(none) => write!(f, "NoNewPrivileges={}", yes_or_no(*none)),
            Property::UnixSocketsOnly => f.write_str("RestrictAddressFamilies=AF_UNIX"),
            Property::PrivateNetwork(private) => {
                write!(f, "PrivateNetwork={}", yes_or_no(*private))
            }
        }
    }
}
