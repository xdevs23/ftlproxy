// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::path::Path;

use ftlproxy_exec_transport::{Address, Listener};
use rustix::system::uname;

pub(crate) struct Startup<'a> {
    render: &'a Path,
    device: &'a str,
    driver: &'a str,
    listeners: Vec<StartedListener>,
}

struct StartedListener {
    described: String,
    bound: Address,
    executor: Address,
    unauthenticated_remote: bool,
}

impl<'a> Startup<'a> {
    pub(crate) fn new(
        render: &'a Path,
        device: &'a str,
        driver: &'a str,
        listeners: &[Listener],
    ) -> Startup<'a> {
        let host = uname().nodename().to_string_lossy().into_owned();
        Startup {
            render,
            device,
            driver,
            listeners: listeners
                .iter()
                .map(|listener| StartedListener {
                    described: listener.to_string(),
                    bound: listener.address(),
                    executor: listener.peer_address(&host),
                    unauthenticated_remote: listener.is_unauthenticated_remote(),
                })
                .collect(),
        }
    }
}

impl fmt::Display for Startup<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "ftlproxy-hostd serving {} (PCI {}, DRM driver {}) on:",
            self.render.display(),
            self.device,
            self.driver
        )?;
        for listener in &self.listeners {
            writeln!(f, "  {}", listener.described)?;
        }
        writeln!(f, "Connect a client with:")?;
        for listener in &self.listeners {
            writeln!(f, "  --executor {}", listener.executor)?;
        }
        for listener in self.listeners.iter().filter(|it| it.unauthenticated_remote) {
            writeln!(
                f,
                "Warning: {} is unencrypted and unauthenticated; any reachable host can submit GPU \
                 work. Bind only to a private LAN or VPN interface.",
                listener.bound
            )?;
        }
        Ok(())
    }
}
