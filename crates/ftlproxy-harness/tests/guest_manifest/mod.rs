// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Manifest {
    pub(crate) kernels: BTreeMap<String, Kernel>,
}

#[derive(Deserialize)]
pub(crate) struct Kernel {
    pub(crate) module: PathBuf,
}

impl Manifest {
    pub(crate) fn read(name: &str) -> Manifest {
        let manifest = env::var_os("FTLPROXY_GUESTS")
            .unwrap_or_else(|| panic!("FTLPROXY_GUESTS names the manifest {name}"));
        serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap()
    }
}

pub(crate) fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}
