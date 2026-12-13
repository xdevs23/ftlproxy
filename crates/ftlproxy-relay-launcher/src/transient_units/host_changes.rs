// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use super::{SOCKET_MODE, ServedVm, scope_unit, service_unit, socket_unit};

pub(crate) struct HostChanges<'a>(pub(crate) &'a ServedVm<'a>);

impl fmt::Display for HostChanges<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let HostChanges(served) = self;
        let vm = served.vm;
        let socket = vm.socket().path().display();
        let (file_noun, sockets) = match served.display_socket {
            Some(display) => (
                "files",
                format!("{socket} and {}", display.path().display()),
            ),
            None => ("file", socket.to_string()),
        };
        writeln!(
            f,
            "ftlproxy-relay-launcher runs the relay for the VM {vm} on the GPU at {render_node}, \
             and creates these transient units of systemd on this host:",
            render_node = served.render_node.path().display(),
        )?;
        writeln!(f, "  {}, which runs this launcher", scope_unit(vm))?;
        writeln!(
            f,
            "  {}, with the socket {file_noun} {sockets} of mode {SOCKET_MODE:04o}, which members \
             of the group {group} may connect to",
            socket_unit(vm),
            group = served.qemu_group,
        )?;
        writeln!(
            f,
            "  {}, which starts a relay for each run of the QEMU of the VM. {sandbox}.",
            service_unit(vm),
            sandbox = served.sandbox(),
        )?;
        write!(
            f,
            "All of it goes away once this launcher ends, Ctrl-C included: systemd stops the \
             socket, removes {sockets} and unloads the units, and a relay that runs for a run of \
             QEMU then ends with that run."
        )
    }
}
