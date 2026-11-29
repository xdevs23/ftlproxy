// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;

use ftlproxy_report::NextStep;
use serde::{Deserialize, Serialize};

use crate::evidence::{EvidenceFileError, read_json};
use crate::relay::Backend;

#[derive(Deserialize, Serialize)]
pub(crate) struct Guests {
    pub qemu: PathBuf,
    pub kernels: BTreeMap<String, ManifestKernel>,
    pub closures: BTreeMap<String, ManifestGuest>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ManifestKernel {
    #[serde(flatten)]
    pub guest: GuestKernel,
    pub module: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct GuestKernel {
    pub image: PathBuf,
    pub initramfs: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum ManifestGuest {
    Test(Closure),
    Nixos {
        systems: BTreeMap<String, NixosSystem>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Closure {
    pub image: PathBuf,
    pub profile: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct NixosSystem {
    pub kernel: GuestKernel,
    pub store_image: PathBuf,
    pub toplevel: PathBuf,
    pub kernel_params: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MissingFromManifest {
    Kernel(String),
    Closure(String),
    NixosKernel { closure: String, kernel: String },
}

impl fmt::Display for MissingFromManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MissingFromManifest::Kernel(name) => write!(
                f,
                "the manifest of the guests in FTLPROXY_GUESTS has no kernel {name:?}; pass one \
                 of its kernels to --kernel"
            ),
            MissingFromManifest::Closure(name) => write!(
                f,
                "the manifest of the guests in FTLPROXY_GUESTS has no closure {name:?}; pass one \
                 of its closures to --closure, or set FTLPROXY_GUESTS to a manifest that has it"
            ),
            MissingFromManifest::NixosKernel { closure, kernel } => write!(
                f,
                "the NixOS system {closure:?} of the manifest of the guests has no system for the \
                 kernel {kernel:?}; pass one of the kernels it has to --kernel"
            ),
        }
    }
}

impl Error for MissingFromManifest {}

impl NextStep for MissingFromManifest {
    fn next_step(&self) -> &'static str {
        match self {
            MissingFromManifest::Kernel(_) => {
                "look up the kernels in the manifest of the guests in FTLPROXY_GUESTS"
            }
            MissingFromManifest::Closure(_) => {
                "look up the closures in the manifest of the guests in FTLPROXY_GUESTS"
            }
            MissingFromManifest::NixosKernel { .. } => {
                "look up the kernels of the NixOS system in the manifest of the guests in FTLPROXY_GUESTS"
            }
        }
    }
}

impl Guests {
    pub(crate) fn from_environment() -> Result<(PathBuf, Guests), GuestsUnavailable> {
        let manifest = GUESTS_MANIFEST
            .read()
            .map_err(GuestsUnavailable::PathUnset)?;
        let guests = read_json(&manifest).map_err(GuestsUnavailable::Unreadable)?;
        Ok((manifest, guests))
    }

    pub(crate) fn kernel(&self, name: &str) -> Result<&ManifestKernel, MissingFromManifest> {
        (self.kernels.get(name)).ok_or_else(|| MissingFromManifest::Kernel(name.to_owned()))
    }

    pub(crate) fn closure(&self, name: &str) -> Result<&ManifestGuest, MissingFromManifest> {
        (self.closures.get(name)).ok_or_else(|| MissingFromManifest::Closure(name.to_owned()))
    }
}

#[derive(Debug)]
pub(crate) enum GuestsUnavailable {
    PathUnset(EnvironmentPathUnset),
    Unreadable(EvidenceFileError),
}

impl fmt::Display for GuestsUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestsUnavailable::PathUnset(_) => {
                f.write_str("cannot find the manifest of the guests")
            }
            GuestsUnavailable::Unreadable(_) => {
                f.write_str("cannot read the manifest of the guests")
            }
        }
    }
}

impl Error for GuestsUnavailable {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            GuestsUnavailable::PathUnset(error) => Some(error),
            GuestsUnavailable::Unreadable(error) => Some(error),
        }
    }
}

impl NextStep for GuestsUnavailable {
    fn next_step(&self) -> &'static str {
        match self {
            GuestsUnavailable::PathUnset(error) => error.next_step(),
            GuestsUnavailable::Unreadable(EvidenceFileError::Invalid { .. }) => {
                "check that FTLPROXY_GUESTS names a manifest of the guests that a Nix output of this tree built, such as guests"
            }
            GuestsUnavailable::Unreadable(error) => error.next_step(),
        }
    }
}

pub(crate) struct Tools {
    pub guests: Guests,
    pub probe: Option<PathBuf>,
    pub test_relay: Option<Backend>,
}

pub(crate) fn probe_from_environment() -> Result<PathBuf, EnvironmentPathUnset> {
    PROBE.read()
}

pub(crate) fn test_relay_from_environment() -> Result<Backend, EnvironmentPathUnset> {
    Ok(Backend {
        program: TEST_RELAY.read()?,
        args: Vec::new(),
    })
}

#[derive(Debug)]
pub(crate) struct EnvironmentPath {
    variable: &'static str,
    file_description: &'static str,
    next_step: &'static str,
}

macro_rules! environment_path {
    ($variable:literal, $file_description:literal, $attribute:literal) => {
        EnvironmentPath {
            variable: $variable,
            file_description: $file_description,
            next_step: concat!(
                "set ",
                $variable,
                " to the path that `nix-build nix -A ",
                $attribute,
                "` prints, or run the harness of a Nix output, such as ftlproxy-harness or \
                 host-harness, which sets it"
            ),
        }
    };
}

pub(crate) static GUESTS_MANIFEST: EnvironmentPath =
    environment_path!("FTLPROXY_GUESTS", "the guests manifest", "guests");
pub(crate) static PROBE: EnvironmentPath =
    environment_path!("FTLPROXY_PROBE", "ftlproxy-probe", "ftlproxy-probe");
pub(crate) static TEST_RELAY: EnvironmentPath = environment_path!(
    "FTLPROXY_TEST_RELAY",
    "ftlproxy-test-relay",
    "ftlproxy-test-relay"
);
pub(crate) static BATCH_SOURCES: EnvironmentPath = environment_path!(
    "FTLPROXY_BATCH_SOURCES",
    "the batch sources",
    "batch-sources"
);

impl EnvironmentPath {
    pub(crate) fn read(&'static self) -> Result<PathBuf, EnvironmentPathUnset> {
        std::env::var_os(self.variable)
            .map(PathBuf::from)
            .ok_or(EnvironmentPathUnset(self))
    }
}

impl NextStep for EnvironmentPath {
    fn next_step(&self) -> &'static str {
        self.next_step
    }
}

#[derive(Debug)]
pub(crate) struct EnvironmentPathUnset(&'static EnvironmentPath);

impl fmt::Display for EnvironmentPathUnset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let EnvironmentPath {
            variable,
            file_description,
            ..
        } = self.0;
        write!(f, "{variable}, the path of {file_description}, is not set")
    }
}

impl Error for EnvironmentPathUnset {}

impl NextStep for EnvironmentPathUnset {
    fn next_step(&self) -> &'static str {
        self.0.next_step()
    }
}
