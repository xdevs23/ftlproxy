// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use ftlproxy_exec::Source;

use super::declaration::{BatchName, Declaration};
use super::error::GpuCheckError;
use crate::batch::file::Batch;
use crate::batch::tools::BatchTools;

pub(super) struct DriverBatches<'a> {
    pub(super) batches: Vec<(&'a BatchName, Batch)>,
    pub(super) skipped: NotForDriver<'a>,
}

pub(super) struct NotForDriver<'a> {
    pub(super) driver: &'a str,
    pub(super) plans: Vec<(&'a BatchName, PathBuf)>,
}

impl<'a> DriverBatches<'a> {
    pub(super) fn select(
        tools: &BatchTools,
        declaration: &'a Declaration,
        executor: &Source,
        driver: &'a str,
    ) -> Result<DriverBatches<'a>, GpuCheckError> {
        let mut batches = Vec::new();
        let mut plans = Vec::new();
        for declared in declaration.batches.iter() {
            let setup = declaration.setup(declared, executor.clone());
            let (batch, left) = (tools
                .batch_of(&setup, &declared.plan_files(), |plan| plan.runs_on(driver)))
            .map_err(|source| GpuCheckError::BatchInvalid {
                batch: declared.name.clone(),
                source: Box::new(source),
            })?;
            plans.extend(left.into_iter().map(|plan| (&declared.name, plan)));
            if !batch.plans.is_empty() {
                batches.push((&declared.name, batch));
            }
        }
        if batches.is_empty() {
            return Err(GpuCheckError::NoPlanForDriver {
                driver: driver.to_owned(),
            });
        }
        Ok(DriverBatches {
            batches,
            skipped: NotForDriver { driver, plans },
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::batch::fixtures::{write, write_plan};
    use crate::batch::gpu_check::fixtures::{batch, declaration, setup};

    const SNAPSHOT: &str = "snapshot.json";

    fn write_declaration(root: &Path, nixos_plan: &str) -> (Declaration, Source) {
        write_plan(root, "xe.toml", &["xe"]);
        write_plan(root, "any.toml", &[]);
        write(&root.join(SNAPSHOT), "{}");
        let batches = vec![
            batch("base", "base", "mirrored", &["xe.toml"]),
            batch("nixos", "nixos", "direct", &[nixos_plan]),
        ];
        (
            declaration(setup(), batches).unwrap(),
            Source::Emulated(SNAPSHOT.into()),
        )
    }

    fn plans_by_batch(selected: &DriverBatches<'_>) -> Vec<(String, Vec<PathBuf>)> {
        (selected.batches.iter())
            .map(|(name, batch)| {
                let plans = batch.plans.iter().map(|plan| plan.path.clone()).collect();
                (name.to_string(), plans)
            })
            .collect()
    }

    fn skipped_plans_by_batch(selected: &DriverBatches<'_>) -> Vec<(String, PathBuf)> {
        (selected.skipped.plans.iter())
            .map(|(name, plan)| (name.to_string(), plan.clone()))
            .collect()
    }

    #[test]
    fn a_batch_runs_the_plans_for_the_driver_of_the_device_and_one_without_any_is_left_out() {
        let root = tempfile::tempdir().unwrap();
        let tools = BatchTools::in_root(root.path());
        let (declaration, executor) = write_declaration(root.path(), "any.toml");
        let on_xe = DriverBatches::select(&tools, &declaration, &executor, "xe").unwrap();
        assert_eq!(
            plans_by_batch(&on_xe),
            [
                ("base".to_owned(), vec![root.path().join("xe.toml")]),
                ("nixos".to_owned(), vec![root.path().join("any.toml")]),
            ]
        );
        assert_eq!(skipped_plans_by_batch(&on_xe), []);
        let on_amdgpu = DriverBatches::select(&tools, &declaration, &executor, "amdgpu").unwrap();
        assert_eq!(
            plans_by_batch(&on_amdgpu),
            [("nixos".to_owned(), vec![root.path().join("any.toml")])]
        );
        assert_eq!(
            skipped_plans_by_batch(&on_amdgpu),
            [("base".to_owned(), root.path().join("xe.toml"))]
        );
        assert_eq!(on_amdgpu.skipped.driver, "amdgpu");
    }

    #[test]
    fn a_check_of_which_no_plan_runs_on_the_driver_of_the_device_runs_no_batch() {
        let root = tempfile::tempdir().unwrap();
        let tools = BatchTools::in_root(root.path());
        let (declaration, executor) = write_declaration(root.path(), "xe.toml");
        let refused = DriverBatches::select(&tools, &declaration, &executor, "amdgpu").err();
        assert!(
            matches!(&refused, Some(GpuCheckError::NoPlanForDriver { driver }) if driver == "amdgpu"),
            "{refused:?}"
        );
    }
}
