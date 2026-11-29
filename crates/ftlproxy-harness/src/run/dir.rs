// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::{Path, PathBuf};

use ftlproxy_guest_shares::{KERNEL_LOG, MODULE, PLAN};
use ftlproxy_residency::ResidencyKind;

use super::{CollectError, Run};
use crate::evidence::utc_now_for_dir_name;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RunDir<'a>(pub &'a Path);

impl RunDir<'_> {
    pub(crate) fn share_in(self) -> PathBuf {
        self.0.join("in")
    }

    pub(crate) fn share_out(self) -> PathBuf {
        self.0.join("out")
    }

    pub(crate) fn module(self) -> PathBuf {
        self.share_in().join(MODULE)
    }

    pub(crate) fn guest_plan(self) -> PathBuf {
        self.share_in().join(PLAN)
    }

    pub(super) fn queries(self) -> PathBuf {
        self.share_in().join("queries.json")
    }

    pub(crate) fn inputs(self) -> PathBuf {
        self.0.join("inputs.json")
    }

    pub(crate) fn collected(self) -> PathBuf {
        self.0.join("collected.json")
    }

    pub(crate) fn console_log(self) -> PathBuf {
        self.0.join("guest.log")
    }

    pub(super) fn transport_config(self) -> PathBuf {
        self.0.join("transport.cfg")
    }

    pub(crate) fn qemu_log(self) -> PathBuf {
        self.0.join("qemu.log")
    }

    pub(super) fn kernel_log_in_share(self) -> PathBuf {
        self.share_out().join(KERNEL_LOG)
    }

    pub(crate) fn kernel_log(self) -> PathBuf {
        self.0.join("dmesg")
    }

    pub(crate) fn relay_output(self) -> PathBuf {
        self.0.join("relay.log")
    }

    pub(crate) fn relay_log_dir(self) -> PathBuf {
        self.0.join("relay")
    }
}

impl Run {
    pub(super) fn create_run_dir(&self) -> Result<PathBuf, CollectError> {
        let now = utc_now_for_dir_name();
        let plan =
            (self.plan.file_stem()).ok_or_else(|| CollectError::PlanUnnamed(self.plan.clone()))?;
        let mut name = format!("{now}-{}", plan.to_string_lossy());
        if let Some(executor) = &self.setup.executor {
            name = format!("{name}-{}", executor.kind());
            if self.setup.residency == ResidencyKind::Direct {
                name = format!("{name}-direct");
            }
        }
        name = format!("{name}-{}", self.setup.kernel);
        fs::create_dir_all(&self.evidence).map_err(|source| {
            CollectError::EvidenceDirUncreatable {
                dir: self.evidence.clone(),
                source,
            }
        })?;
        let dir = fs::canonicalize(&self.evidence)
            .map_err(|source| CollectError::EvidenceDirUnresolvable {
                dir: self.evidence.clone(),
                source,
            })?
            .join(name);
        for created in [
            dir.clone(),
            RunDir(&dir).share_in(),
            RunDir(&dir).share_out(),
        ] {
            fs::create_dir(&created).map_err(|source| CollectError::RunDirUncreatable {
                dir: created,
                source,
            })?;
        }
        Ok(dir)
    }
}

pub(crate) fn write_run_file(file: &Path, contents: impl AsRef<[u8]>) -> Result<(), CollectError> {
    fs::write(file, contents).map_err(|source| CollectError::RunFileUnwritable {
        file: file.to_owned(),
        source,
    })
}
