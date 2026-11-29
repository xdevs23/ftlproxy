// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_residency::ResidencyKind;
use serde::Deserialize;

use super::error::GpuCheckError;
use crate::batch::plans::PlanFiles;
use crate::qemu::MemoryMib;
use crate::run::{GuestSettings, Setup};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    kernel: String,
    memory: MemoryMib,
    cpus: NonZeroU32,
    pub(super) batches: DeclaredBatches,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Vec<DeclaredBatch>")]
pub(super) struct DeclaredBatches(Vec<DeclaredBatch>);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeclaredBatch {
    pub(super) name: BatchName,
    closure: String,
    residency: ResidencyKind,
    plans: DeclaredPlans,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Vec<PathBuf>")]
struct DeclaredPlans(Vec<PathBuf>);

impl Declaration {
    pub(super) fn read(file: &Path) -> Result<Declaration, GpuCheckError> {
        let text =
            fs::read_to_string(file).map_err(|source| GpuCheckError::DeclarationUnreadable {
                file: file.to_owned(),
                source,
            })?;
        toml::from_str(&text).map_err(|source| GpuCheckError::DeclarationInvalid {
            file: file.to_owned(),
            source,
        })
    }

    pub(super) fn setup(&self, batch: &DeclaredBatch, executor: Source) -> Setup {
        Setup {
            kernel: self.kernel.clone(),
            residency: batch.residency,
            executor: Some(executor),
            guest: GuestSettings {
                closure: batch.closure.clone(),
                memory: self.memory,
                cpus: self.cpus.get(),
                arguments: Vec::new(),
            },
        }
    }
}

impl DeclaredBatches {
    pub(super) fn iter(&self) -> impl Iterator<Item = &DeclaredBatch> {
        self.0.iter()
    }
}

impl TryFrom<Vec<DeclaredBatch>> for DeclaredBatches {
    type Error = DeclarationUnfit;

    fn try_from(batches: Vec<DeclaredBatch>) -> Result<DeclaredBatches, DeclarationUnfit> {
        if batches.is_empty() {
            return Err(DeclarationUnfit::NoBatch);
        }
        let mut names = BTreeSet::new();
        match batches.iter().find(|batch| !names.insert(&batch.name)) {
            Some(taken) => Err(DeclarationUnfit::BatchNameTaken(taken.name.to_string())),
            None => Ok(DeclaredBatches(batches)),
        }
    }
}

impl TryFrom<Vec<PathBuf>> for DeclaredPlans {
    type Error = DeclarationUnfit;

    fn try_from(plans: Vec<PathBuf>) -> Result<DeclaredPlans, DeclarationUnfit> {
        if plans.is_empty() {
            Err(DeclarationUnfit::NoPlan)
        } else {
            Ok(DeclaredPlans(plans))
        }
    }
}

impl DeclaredBatch {
    pub(super) fn plan_files(&self) -> PlanFiles {
        PlanFiles {
            plans: self.plans.0.clone(),
            plan_settings: None,
        }
    }
}

#[derive(Debug)]
pub(super) enum DeclarationUnfit {
    NoBatch,
    BatchNameTaken(String),
    NoPlan,
}

impl fmt::Display for DeclarationUnfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeclarationUnfit::NoBatch => {
                f.write_str("the declaration does not list a batch: list at least one")
            }
            DeclarationUnfit::BatchNameTaken(name) => write!(
                f,
                "two batches have the name {name:?}: give each batch a name of its own"
            ),
            DeclarationUnfit::NoPlan => {
                f.write_str("a batch does not list a plan: list at least one in each batch")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct BatchName(String);

impl BatchName {
    pub(super) fn dir_in(&self, dir: &Path) -> PathBuf {
        dir.join(&self.0)
    }
}

impl TryFrom<String> for BatchName {
    type Error = NotAFileName;

    fn try_from(name: String) -> Result<BatchName, NotAFileName> {
        let components: Vec<_> = Path::new(&name).components().collect();
        match components[..] {
            [Component::Normal(part)] if part == name.as_str() => Ok(BatchName(name)),
            _ => Err(NotAFileName(name)),
        }
    }
}

impl fmt::Display for BatchName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug)]
pub(crate) struct NotAFileName(String);

impl fmt::Display for NotAFileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the batch name {:?} is not a file name: name each batch with a file name without a \
             slash, other than . and ..",
            self.0
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::gpu_check::fixtures::{self, declaration, setup};

    fn batch(name: &str, plans: &[&str]) -> toml::Table {
        fixtures::batch(name, "nixos", "direct", plans)
    }

    fn setup_with(key: &str, value: impl Into<toml::Value>) -> toml::Table {
        let mut setup = setup();
        let _replaced = setup.insert(key.to_owned(), value.into());
        setup
    }

    #[test]
    fn a_batch_name_names_a_directory_inside_the_directory_of_the_check() {
        let check = Path::new("/check");
        let name = BatchName::try_from("nixos".to_owned()).unwrap();
        assert_eq!(name.dir_in(check), Path::new("/check/nixos"));
        for outside in ["", ".", "..", "a/b", "/abs", "base/"] {
            let refused = BatchName::try_from(outside.to_owned());
            assert!(refused.is_err(), "{outside:?}: {refused:?}");
        }
    }

    #[test]
    fn every_run_of_a_batch_has_the_shared_setup_and_the_guest_and_residency_of_its_batch() {
        let declaration =
            declaration(setup(), vec![batch("nixos", &["tests/plans/a.toml"])]).unwrap();
        let executor: Source = "node:/dev/dri/renderD129".parse().unwrap();
        let batch = declaration.batches.iter().next().unwrap();
        let setup = declaration.setup(batch, executor.clone());
        assert_eq!(
            (setup.kernel, setup.residency, setup.executor),
            ("k7_2".to_owned(), ResidencyKind::Direct, Some(executor))
        );
        assert_eq!(
            setup.guest,
            GuestSettings {
                closure: "nixos".into(),
                memory: MemoryMib(1024),
                cpus: 2,
                arguments: Vec::new(),
            }
        );
        assert_eq!(batch.plan_files().plans, [Path::new("tests/plans/a.toml")]);
    }

    #[test]
    fn a_declaration_that_cannot_run_fails_as_it_is_read() {
        let plan = ["tests/plans/a.toml"];
        for (setup, batches) in [
            (setup(), vec![]),
            (setup(), vec![batch("b", &[])]),
            (setup(), vec![batch("b", &plan), batch("b", &plan)]),
            (setup_with("timeout", 60), vec![batch("b", &plan)]),
            (setup_with("cpus", 0), vec![batch("b", &plan)]),
        ] {
            let read = declaration(setup.clone(), batches.clone());
            assert!(read.is_err(), "{setup:?} {batches:?}");
        }
    }
}
