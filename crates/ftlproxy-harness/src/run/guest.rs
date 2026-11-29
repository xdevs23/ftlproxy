// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::fs;

use ftlproxy_guest_shares::SHARES;
use ftlproxy_qemu::{DirectKernel, Drive, Monitor, QemuId, QemuIdUnfit, Virtfs};

use super::{CollectError, Run, RunDir};
use crate::booted::{BootedGuest, GuestToBoot, GuestUnbootable};
use crate::guests::Guests;
use crate::sockets::MonitorSocket;

impl Run {
    pub(super) fn booted_guest<'a>(
        &self,
        guests: &'a Guests,
    ) -> Result<BootedGuest<'a>, CollectError> {
        let setup = &self.setup;
        let closure = || setup.guest.closure.clone();
        let unbootable = |reason| Err(CollectError::GuestUnbootable(reason));
        match (setup.guest_to_boot(guests)?, &self.module) {
            (GuestToBoot::Test { kernel, closure }, Some(module)) => Ok(BootedGuest::Test {
                kernel: &kernel.guest,
                closure,
                module: fs::read(module).map_err(|source| CollectError::ModuleUnreadable {
                    module: module.clone(),
                    source,
                })?,
                copying: setup.copying(),
            }),
            (GuestToBoot::Nixos(system), None) => Ok(BootedGuest::Nixos(system)),
            (GuestToBoot::Test { .. }, None) => {
                unbootable(GuestUnbootable::TestGuestWithoutModule { closure: closure() })
            }
            (GuestToBoot::Nixos(_), Some(_)) => {
                unbootable(GuestUnbootable::NixosSystemWithModule { closure: closure() })
            }
        }
    }

    pub(super) fn guest_arguments(
        &self,
        guest: &BootedGuest<'_>,
        dir: RunDir<'_>,
        monitor: &MonitorSocket,
    ) -> Result<Vec<OsString>, CollectError> {
        let kernel = guest.kernel();
        let append = [CONSOLE_ARGUMENTS, PANIC_ON_FIRST_KERNEL_BUG]
            .map(str::to_owned)
            .into_iter()
            .chain(guest.kernel_arguments())
            .collect::<Vec<_>>()
            .join(" ");
        let kernel = DirectKernel {
            image: &kernel.image,
            initramfs: &kernel.initramfs,
            append: &append,
        };
        let store = Drive::new(guest.store_image(), true).map_err(CollectError::StoreImageUnfit)?;
        let (share_in, share_out) = (dir.share_in(), dir.share_out());
        let input = Virtfs {
            path: &share_in,
            tag: INPUT_TAG,
            readonly: true,
        };
        let output = Virtfs {
            path: &share_out,
            tag: OUTPUT_TAG,
            readonly: false,
        };
        let monitor = Monitor {
            id: monitor.id,
            socket: monitor.socket.path(),
        };
        let arguments = [
            "-machine",
            "q35,accel=kvm",
            "-cpu",
            "host",
            "-smp",
            &self.setup.guest.cpus.to_string(),
            "-nodefaults",
            "-no-user-config",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-no-reboot",
            "-run-with",
            "exit-with-parent=on",
            "-nic",
            "none",
        ]
        .into_iter()
        .map(OsString::from)
        .chain(kernel.arguments())
        .chain(store.arguments())
        .chain(input.arguments())
        .chain(output.arguments())
        .chain(monitor.arguments())
        .collect();
        Ok(arguments)
    }
}

const CONSOLE_ARGUMENTS: &str = "console=ttyS0 printk.devkmsg=on";

const PANIC_ON_FIRST_KERNEL_BUG: &str =
    "panic=-1 panic_on_warn=1 oops=panic hung_task_panic=1 softlockup_panic=1";

const INPUT_TAG: QemuId<'static> = shares_tag(SHARES.input.tag);

const OUTPUT_TAG: QemuId<'static> = shares_tag(SHARES.output.tag);

const fn shares_tag(tag: &'static str) -> QemuId<'static> {
    match QemuId::new(tag) {
        Ok(tag) => tag,
        Err(QemuIdUnfit) => panic!("a tag of shares.toml does not have the form of a QEMU id"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use ftlproxy_qemu::SocketPath;
    use ftlproxy_residency::ResidencyKind;

    use super::super::fixtures::{run, tools_never_started};
    use super::*;
    use crate::guests::{GuestKernel, ManifestGuest, MissingFromManifest, NixosSystem};

    fn guests_with_nixos_system() -> Guests {
        let mut guests = tools_never_started(Path::new("/store")).guests;
        let system = NixosSystem {
            kernel: GuestKernel {
                image: "/store/kernel/bzImage".into(),
                initramfs: "/store/initrd/initrd".into(),
            },
            store_image: "/store/image/closure.erofs".into(),
            toplevel: "/store/system".into(),
            kernel_params: vec!["boot.panic_on_fail".into()],
        };
        let systems = BTreeMap::from([("k7_2".into(), system)]);
        let _replaced = guests
            .closures
            .insert("nixos".into(), ManifestGuest::Nixos { systems });
        guests
    }

    #[test]
    fn a_nixos_system_boots_through_its_init_with_its_kernel_arguments_without_a_module() {
        let guests = guests_with_nixos_system();
        let mut nixos = run(Some("snapshot:s.json"), None);
        nixos.module = None;
        nixos.setup.residency = ResidencyKind::Direct;
        nixos.setup.guest.closure = "nixos".into();
        let guest = nixos.booted_guest(&guests).unwrap();
        assert_eq!(
            guest.kernel_arguments(),
            ["init=/store/system/init", "boot.panic_on_fail"]
        );
        assert_eq!(guest.store_image(), Path::new("/store/image/closure.erofs"));
        nixos.setup.kernel = "k7_3".into();
        let missing = nixos.booted_guest(&guests).err().unwrap();
        assert!(
            matches!(
                &missing,
                CollectError::NotInManifest(MissingFromManifest::NixosKernel { closure, kernel })
                    if closure == "nixos" && kernel == "k7_3"
            ),
            "{missing:?}"
        );
    }

    #[test]
    fn a_run_refuses_a_guest_that_does_not_fit_its_module_or_its_residency() {
        let guests = guests_with_nixos_system();
        let refusal = |closure: &str, module: Option<&str>, residency| {
            let mut run = run(Some("snapshot:s.json"), None);
            run.setup.guest.closure = closure.into();
            run.setup.residency = residency;
            run.module = module.map(PathBuf::from);
            match run.booted_guest(&guests).err() {
                Some(CollectError::GuestUnbootable(reason)) => reason,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            refusal("base", None, ResidencyKind::Mirrored),
            GuestUnbootable::TestGuestWithoutModule {
                closure: "base".into()
            }
        );
        assert_eq!(
            refusal("nixos", Some("module.ko"), ResidencyKind::Direct),
            GuestUnbootable::NixosSystemWithModule {
                closure: "nixos".into()
            }
        );
        assert_eq!(
            refusal("nixos", None, ResidencyKind::Mirrored),
            GuestUnbootable::NixosSystemCopying {
                closure: "nixos".into()
            }
        );
    }

    #[test]
    fn a_guest_ends_with_its_store_drive_its_two_shares_by_their_tags_and_its_monitor() {
        let guests = guests_with_nixos_system();
        let mut nixos = run(Some("snapshot:s.json"), None);
        nixos.module = None;
        nixos.setup.residency = ResidencyKind::Direct;
        nixos.setup.guest.closure = "nixos".into();
        let guest = nixos.booted_guest(&guests).unwrap();
        let dir = RunDir(Path::new("/runs/a,b"));
        let monitor = MonitorSocket {
            id: QemuId::new("q").unwrap(),
            socket: SocketPath::new("/sockets/a,b/q".into()).unwrap(),
        };

        let arguments = nixos.guest_arguments(&guest, dir, &monitor).unwrap();

        let (share_in, share_out) = (dir.share_in(), dir.share_out());
        let tag = |tag| QemuId::new(tag).unwrap();
        let store = Drive::new(Path::new("/store/image/closure.erofs"), true).unwrap();
        let input = Virtfs {
            path: &share_in,
            tag: tag(SHARES.input.tag),
            readonly: true,
        };
        let output = Virtfs {
            path: &share_out,
            tag: tag(SHARES.output.tag),
            readonly: false,
        };
        let expected = [
            &store.arguments()[..],
            &input.arguments(),
            &output.arguments(),
            &Monitor {
                id: monitor.id,
                socket: monitor.socket.path(),
            }
            .arguments(),
        ]
        .concat();
        assert!(arguments.ends_with(&expected), "{arguments:?}");
    }
}
