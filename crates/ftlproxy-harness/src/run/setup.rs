// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_exec::Source;
use ftlproxy_plan::Argument;
use ftlproxy_residency::ResidencyKind;
use serde::{Deserialize, Serialize};

use crate::booted::{GuestToBoot, GuestUnbootable, NoGuestToBoot};
use crate::guests::{Guests, ManifestGuest, MissingFromManifest};
use crate::qemu::MemoryMib;

#[derive(Clone, Debug, clap::Args)]
pub(crate) struct Setup {
    /// The guest kernel, by its name in the manifest, such as `k7_2`.
    #[arg(long)]
    pub kernel: String,
    /// Where the objects of the guest reside.
    #[arg(long, default_value_t = ResidencyKind::Mirrored)]
    pub residency: ResidencyKind,
    /// The executor of the calls of the module: snapshot:<file>, emulated:<snapshot file>,
    /// vsock:<cid>:<port>, tcp:<host or ip>:<port>, unix:<path> or node:<render node>. Without one,
    /// the guest has no transport device.
    #[arg(long)]
    pub executor: Option<Source>,
    #[command(flatten)]
    pub guest: GuestSettings,
}

impl Setup {
    pub(super) fn copying(&self) -> bool {
        self.executor.is_some() && self.residency == ResidencyKind::Mirrored
    }

    pub(crate) fn guest_to_boot<'a>(
        &self,
        guests: &'a Guests,
    ) -> Result<GuestToBoot<'a>, NoGuestToBoot> {
        let closure = &self.guest.closure;
        match guests
            .closure(closure)
            .map_err(NoGuestToBoot::NotInManifest)?
        {
            ManifestGuest::Test(image) => Ok(GuestToBoot::Test {
                kernel: guests
                    .kernel(&self.kernel)
                    .map_err(NoGuestToBoot::NotInManifest)?,
                closure: image,
            }),
            ManifestGuest::Nixos { .. } if self.copying() => Err(NoGuestToBoot::Unbootable(
                GuestUnbootable::NixosSystemCopying {
                    closure: closure.clone(),
                },
            )),
            ManifestGuest::Nixos { systems } => (systems.get(&self.kernel).map(GuestToBoot::Nixos))
                .ok_or_else(|| {
                    NoGuestToBoot::NotInManifest(MissingFromManifest::NixosKernel {
                        closure: closure.clone(),
                        kernel: self.kernel.clone(),
                    })
                }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, clap::Args, Deserialize, Serialize)]
pub(crate) struct GuestSettings {
    /// The guest, by its name in the manifest: the closure of a test guest, such as base, or a
    /// NixOS system, such as nixos.
    #[arg(long)]
    pub closure: String,
    /// The RAM of the guest, in MiB. The guest reports it in `MEM_REGIONS`.
    #[arg(long)]
    #[serde(rename = "memory_mib")]
    pub memory: MemoryMib,
    /// The CPUs of the guest.
    #[arg(long)]
    pub cpus: u32,
    /// The value of a parameter of the plan, as `<name>=<value>`, once for each parameter.
    #[arg(long = "param", value_name = "NAME=VALUE")]
    pub arguments: Vec<Argument>,
}
