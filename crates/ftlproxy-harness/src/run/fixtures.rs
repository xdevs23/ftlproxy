// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::path::Path;

use ftlproxy_residency::ResidencyKind;

use super::{GuestSettings, Run, Setup};
use crate::guests::{Closure, GuestKernel, Guests, ManifestGuest, ManifestKernel, Tools};
use crate::qemu::MemoryMib;
use crate::relay::Backend;

pub(super) fn run(executor: Option<&str>, host_log: Option<&Path>) -> Run {
    Run {
        setup: Setup {
            kernel: "k7_2".into(),
            residency: ResidencyKind::Mirrored,
            executor: executor.map(|executor| executor.parse().unwrap()),
            guest: GuestSettings {
                closure: "base".into(),
                memory: MemoryMib(2048),
                cpus: 4,
                arguments: Vec::new(),
            },
        },
        module: Some("module.ko".into()),
        plan: "plan.toml".into(),
        host_log: host_log.map(Path::to_owned),
        relay_socket: None,
        evidence: "evidence".into(),
    }
}

pub(super) fn tools_never_started(dir: &Path) -> Tools {
    let guests = Guests {
        qemu: dir.join("qemu"),
        kernels: BTreeMap::from([(
            "k7_2".into(),
            ManifestKernel {
                guest: GuestKernel {
                    image: dir.join("bzImage"),
                    initramfs: dir.join("initrd"),
                },
                module: dir.join("module.ko"),
            },
        )]),
        closures: BTreeMap::from([(
            "base".into(),
            ManifestGuest::Test(Closure {
                image: dir.join("closure.erofs"),
                profile: dir.join("profile"),
            }),
        )]),
    };
    Tools {
        guests,
        probe: Some(dir.join("probe")),
        test_relay: Some(Backend {
            program: dir.join("relay"),
            args: Vec::new(),
        }),
    }
}
