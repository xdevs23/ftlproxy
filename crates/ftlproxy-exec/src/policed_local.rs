// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;
use std::sync::Arc;

use ftlproxy_exec_local::{Local, LocalOpenError, WakeSignal};
use ftlproxy_exec_wrappers::Policed;
use ftlproxy_host_driver::HostVendorDriver;
use ftlproxy_log::Log;

/// # Errors
///
/// As [`Local::open`] fails.
pub fn open_policed_local<V: HostVendorDriver>(
    render: PathBuf,
    wake: WakeSignal,
    log: Option<Arc<Log>>,
    pick: impl FnOnce(&[u8]) -> Option<V>,
) -> Result<Policed<Local<V>, V>, LocalOpenError> {
    let local = Local::open(render, wake, log, pick)?;
    let vendor = local.vendor();
    Ok(Policed::new(local, vendor))
}
