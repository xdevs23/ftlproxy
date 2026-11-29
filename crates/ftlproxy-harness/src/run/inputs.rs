// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use ftlproxy_plan::Argument;
use ftlproxy_residency::ResidencyKind;
use serde::{Deserialize, Serialize};

use crate::booted::BootedInputs;
use crate::guests::GuestKernel;
use crate::qemu::MemoryMib;
use crate::transport::Relay;

#[derive(Deserialize, Serialize)]
pub(crate) struct Inputs {
    pub plan_sha256: String,
    pub arguments: Vec<Argument>,
    pub guest_plan_sha256: String,
    pub kernel_name: String,
    pub kernel: GuestKernel,
    #[serde(flatten)]
    pub guest: BootedInputs,
    pub qemu: PathBuf,
    pub memory_mib: MemoryMib,
    pub cpus: u32,
    pub residency: ResidencyKind,
    pub executor: Option<String>,
    pub snapshot_sha256: Option<String>,
    pub relay: Option<Relay>,
    pub probe: Option<PathBuf>,
}
