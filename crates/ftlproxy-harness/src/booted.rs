// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::path::Path;

use ftlproxy_report::NextStep;
use serde::{Deserialize, Serialize};

use crate::evidence::sha256;
use crate::guests::{Closure, GuestKernel, ManifestKernel, MissingFromManifest, NixosSystem};
use crate::run::{CollectError, RunDir, write_run_file};

pub(crate) enum GuestToBoot<'a> {
    Test {
        kernel: &'a ManifestKernel,
        closure: &'a Closure,
    },
    Nixos(&'a NixosSystem),
}

impl GuestToBoot<'_> {
    pub(crate) fn module_from_manifest(&self) -> Option<&Path> {
        match self {
            GuestToBoot::Test { kernel, .. } => Some(&kernel.module),
            GuestToBoot::Nixos(_) => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoGuestToBoot {
    NotInManifest(MissingFromManifest),
    Unbootable(GuestUnbootable),
}

impl fmt::Display for NoGuestToBoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoGuestToBoot::NotInManifest(_) => {
                f.write_str("cannot find the guest in the manifest of the guests")
            }
            NoGuestToBoot::Unbootable(_) => f.write_str("cannot boot the guest"),
        }
    }
}

impl Error for NoGuestToBoot {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            NoGuestToBoot::NotInManifest(missing) => Some(missing),
            NoGuestToBoot::Unbootable(reason) => Some(reason),
        }
    }
}

impl NextStep for NoGuestToBoot {
    fn next_step(&self) -> &'static str {
        match self {
            NoGuestToBoot::NotInManifest(missing) => missing.next_step(),
            NoGuestToBoot::Unbootable(reason) => reason.next_step(),
        }
    }
}

pub(crate) enum BootedGuest<'a> {
    Test {
        kernel: &'a GuestKernel,
        closure: &'a Closure,
        module: Vec<u8>,
        copying: bool,
    },
    Nixos(&'a NixosSystem),
}

impl BootedGuest<'_> {
    pub(crate) fn kernel(&self) -> &GuestKernel {
        match self {
            BootedGuest::Test { kernel, .. } => kernel,
            BootedGuest::Nixos(system) => &system.kernel,
        }
    }

    pub(crate) fn store_image(&self) -> &Path {
        match self {
            BootedGuest::Test { closure, .. } => &closure.image,
            BootedGuest::Nixos(system) => &system.store_image,
        }
    }

    pub(crate) fn kernel_arguments(&self) -> Vec<String> {
        match self {
            BootedGuest::Test {
                closure, copying, ..
            } => [format!("ftlproxy_profile={}", closure.profile.display())]
                .into_iter()
                .chain(copying.then(|| "ftlproxy_copying=1".to_owned()))
                .collect(),
            BootedGuest::Nixos(system) => {
                [format!("init={}", system.toplevel.join("init").display())]
                    .into_iter()
                    .chain(system.kernel_params.iter().cloned())
                    .collect()
            }
        }
    }

    pub(crate) fn fill_share_in(&self, dir: RunDir<'_>) -> Result<(), CollectError> {
        match self {
            BootedGuest::Test { module, .. } => write_run_file(&dir.module(), module),
            BootedGuest::Nixos(_) => Ok(()),
        }
    }

    pub(crate) fn inputs(&self, closure_name: String) -> BootedInputs {
        match self {
            BootedGuest::Test {
                closure, module, ..
            } => BootedInputs::Test {
                closure_name,
                closure: (*closure).clone(),
                module_sha256: sha256(module),
            },
            BootedGuest::Nixos(system) => BootedInputs::Nixos {
                nixos_system_name: closure_name,
                nixos_system: (*system).clone(),
            },
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum BootedInputs {
    Test {
        closure_name: String,
        closure: Closure,
        module_sha256: String,
    },
    Nixos {
        nixos_system_name: String,
        nixos_system: NixosSystem,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GuestUnbootable {
    TestGuestWithoutModule { closure: String },
    NixosSystemWithModule { closure: String },
    NixosSystemCopying { closure: String },
}

impl fmt::Display for GuestUnbootable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestUnbootable::TestGuestWithoutModule { closure } => write!(
                f,
                "the closure {closure:?} is a test guest, which loads the module under test of \
                 the run, and the run has none"
            ),
            GuestUnbootable::NixosSystemWithModule { closure } => write!(
                f,
                "the closure {closure:?} is a NixOS system, which carries its own guest module, \
                 and the run has a module"
            ),
            GuestUnbootable::NixosSystemCopying { closure } => write!(
                f,
                "the NixOS system {closure:?} runs only under the direct residency, as the VM of \
                 a person does"
            ),
        }
    }
}

impl Error for GuestUnbootable {}

impl NextStep for GuestUnbootable {
    fn next_step(&self) -> &'static str {
        match self {
            GuestUnbootable::TestGuestWithoutModule { .. } => {
                "pass --module with the module built for the kernel of the run"
            }
            GuestUnbootable::NixosSystemWithModule { .. } => "leave out --module",
            GuestUnbootable::NixosSystemCopying { .. } => "pass --residency direct",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inputs_of_a_nixos_system_read_back_as_a_nixos_system() {
        let system = NixosSystem {
            kernel: GuestKernel {
                image: "bzImage".into(),
                initramfs: "initrd".into(),
            },
            store_image: "closure.erofs".into(),
            toplevel: "system".into(),
            kernel_params: Vec::new(),
        };
        let inputs = BootedGuest::Nixos(&system).inputs("nixos".into());
        let text = serde_json::to_string(&inputs).unwrap();
        let read: BootedInputs = serde_json::from_str(&text).unwrap();
        assert!(
            matches!(&read, BootedInputs::Nixos { nixos_system_name, .. } if nixos_system_name == "nixos"),
            "{text}"
        );
    }
}
