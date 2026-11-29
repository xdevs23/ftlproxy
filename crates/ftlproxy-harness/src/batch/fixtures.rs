// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_residency::ResidencyKind;

use super::file::{BATCH_FILE, Batch, BatchPlan, BatchSetup};
use super::plans::PlanFiles;
use super::sources::BatchSources;
use crate::evidence::write_json;
use crate::guests::{Closure, GuestKernel, Guests, ManifestGuest, ManifestKernel, NixosSystem};
use crate::qemu::MemoryMib;
use crate::relay::Backend;
use crate::run::{GuestSettings, Setup};

pub(super) fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

pub(super) fn store(root: &Path) -> Guests {
    let store = root.join("store");
    for file in [
        "k-linux/bzImage",
        "i-initramfs/initrd",
        "c-closure/closure.erofs",
        "b-blender/closure.erofs",
    ] {
        write(&store.join(file), file);
    }
    let store = fs::canonicalize(store).unwrap();
    Guests {
        qemu: store.join("q-qemu/bin/qemu-system-x86_64"),
        kernels: BTreeMap::from([(
            "k7_2".into(),
            ManifestKernel {
                guest: GuestKernel {
                    image: store.join("k-linux/bzImage"),
                    initramfs: store.join("i-initramfs/initrd"),
                },
                module: store.join("m-module/lib/modules/7.2.0/extra/ftlproxy.ko"),
            },
        )]),
        closures: BTreeMap::from([
            (
                "base".into(),
                ManifestGuest::Test(Closure {
                    image: store.join("c-closure/closure.erofs"),
                    profile: store.join("p-profile"),
                }),
            ),
            (
                "blender".into(),
                ManifestGuest::Test(Closure {
                    image: store.join("b-blender/closure.erofs"),
                    profile: store.join("p-blender-profile"),
                }),
            ),
            (
                "nixos".into(),
                ManifestGuest::Nixos {
                    systems: BTreeMap::from([(
                        "k7_2".into(),
                        NixosSystem {
                            kernel: GuestKernel {
                                image: store.join("n-linux/bzImage"),
                                initramfs: store.join("n-initrd/initrd"),
                            },
                            store_image: store.join("n-closure/closure.erofs"),
                            toplevel: store.join("n-system"),
                            kernel_params: Vec::new(),
                        },
                    )]),
                },
            ),
        ]),
    }
}

pub(super) fn sources(root: &Path) -> BatchSources {
    BatchSources {
        dir: root.to_owned(),
    }
}

pub(super) fn write_plan(root: &Path, plan: &str, drivers: &[&str]) {
    let mut text = toml::Table::new();
    if !drivers.is_empty() {
        let _no_earlier_drivers = text.insert("drivers".into(), drivers.to_vec().into());
    }
    let step = toml::toml! {
        name = "a"
        action.syncobj = "/dev/null"
    };
    let _no_earlier_step = text.insert("step".into(), vec![step].into());
    write(&root.join(plan), &text.to_string());
}

pub(super) fn plan_files(root: &Path, plans: &[&str]) -> PlanFiles {
    for plan in plans {
        write_plan(root, plan, &[]);
    }
    PlanFiles {
        plans: plans.iter().map(PathBuf::from).collect(),
        plan_settings: None,
    }
}

pub(super) fn setup(root: &Path) -> Setup {
    write(&root.join("snapshot-of-device.json"), "{}");
    Setup {
        kernel: "k7_2".into(),
        residency: ResidencyKind::Mirrored,
        executor: Some(Source::Emulated("snapshot-of-device.json".into())),
        guest: GuestSettings {
            closure: "base".into(),
            memory: MemoryMib(2048),
            cpus: 4,
            arguments: Vec::new(),
        },
    }
}

pub(crate) fn write_batch(dir: &Path, plans: &[PathBuf]) {
    write_json(&dir.join(BATCH_FILE), &batch_of(dir, plans)).unwrap();
}

pub(super) fn batch_of(root: &Path, plans: &[PathBuf]) -> Batch {
    let setup = setup(root);
    Batch {
        guests: PathBuf::new(),
        backend: Backend {
            program: PathBuf::new(),
            args: Vec::new(),
        },
        probe: PathBuf::new(),
        setup: BatchSetup::of(&setup),
        plans: plans
            .iter()
            .map(|path| BatchPlan {
                path: path.clone(),
                guest: setup.guest.clone(),
            })
            .collect(),
    }
}
