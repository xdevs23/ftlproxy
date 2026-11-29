// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use ftlproxy_plan::Plan;

use super::error::BatchError;
use super::file::{Batch, BatchSetup};
use super::plans::PlanFiles;
use super::sources::BatchSources;
use crate::guests::{Guests, Tools, probe_from_environment, test_relay_from_environment};
use crate::relay::Backend;
use crate::run::Setup;

pub(super) struct BatchTools {
    pub(super) sources: BatchSources,
    manifest: PathBuf,
    guests: Guests,
    backend: Backend,
    probe: PathBuf,
}

impl BatchTools {
    pub(super) fn from_environment() -> Result<BatchTools, BatchError> {
        let (manifest, guests) = Guests::from_environment().map_err(BatchError::Guests)?;
        Ok(BatchTools {
            sources: BatchSources::from_environment().map_err(BatchError::PathUnset)?,
            manifest,
            guests,
            backend: test_relay_from_environment().map_err(BatchError::PathUnset)?,
            probe: probe_from_environment().map_err(BatchError::PathUnset)?,
        })
    }

    pub(super) fn batch(&self, setup: &Setup, plan_files: &PlanFiles) -> Result<Batch, BatchError> {
        let (batch, _every_plan_runs) = self.batch_of(setup, plan_files, |_| true)?;
        Ok(batch)
    }

    pub(super) fn batch_of(
        &self,
        setup: &Setup,
        plan_files: &PlanFiles,
        mut runs: impl FnMut(&Plan) -> bool,
    ) -> Result<(Batch, Vec<PathBuf>), BatchError> {
        let executor = (setup.executor.as_ref())
            .map(|executor| executor.map_file(|snapshot| self.sources.file(snapshot)))
            .transpose()?;
        let setup = Setup {
            executor,
            ..setup.clone()
        };
        let (taken, left): (Vec<_>, Vec<_>) =
            (plan_files.check(&self.sources, &setup, &self.guests)?)
                .into_iter()
                .partition(|(_, plan)| runs(plan));
        let batch = Batch {
            guests: self.manifest.clone(),
            backend: self.backend.clone(),
            probe: self.probe.clone(),
            plans: taken.into_iter().map(|(file, _)| file).collect(),
            setup: BatchSetup::of(&setup),
        };
        Ok((batch, left.into_iter().map(|(file, _)| file.path).collect()))
    }

    #[cfg(test)]
    pub(super) fn in_root(root: &std::path::Path) -> BatchTools {
        BatchTools {
            sources: super::fixtures::sources(root),
            manifest: root.join("guests.json"),
            guests: super::fixtures::store(root),
            backend: Backend {
                program: root.join("relay"),
                args: Vec::new(),
            },
            probe: root.join("probe"),
        }
    }

    pub(super) fn into_run_tools(self) -> Tools {
        Tools {
            guests: self.guests,
            probe: Some(self.probe),
            test_relay: Some(self.backend),
        }
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_exec::Source;
    use ftlproxy_residency::ResidencyKind;

    use super::*;
    use crate::batch::file::BatchPlan;
    use crate::batch::fixtures::{plan_files, setup, write};
    use crate::run::GuestSettings;

    #[test]
    fn each_plan_runs_with_its_guest_settings_and_only_a_test_guest_loads_the_kernel_module() {
        let root = tempfile::tempdir().unwrap();
        let setup = Setup {
            residency: ResidencyKind::Direct,
            ..setup(root.path())
        };
        let mut plan_files = plan_files(root.path(), &["one.toml", "two.toml", "three.toml"]);
        let settings = root.path().join("settings.toml");
        write(
            &settings,
            "[\"two.toml\"]\nclosure = \"blender\"\ncpus = 2\n\n[\"three.toml\"]\nclosure = \"nixos\"\n",
        );
        plan_files.plan_settings = Some(settings);
        let tools = BatchTools::in_root(root.path());
        let batch = tools.batch(&setup, &plan_files).unwrap();

        assert_eq!(
            (batch.guests, batch.backend, batch.probe),
            (tools.manifest, tools.backend, tools.probe)
        );
        let guests = tools.guests;
        assert_eq!(
            batch.setup.executor,
            Some(Source::Emulated(
                root.path().join("snapshot-of-device.json")
            ))
        );
        let guest = setup.guest.clone();
        let two = GuestSettings {
            closure: "blender".into(),
            cpus: 2,
            ..guest.clone()
        };
        let three = GuestSettings {
            closure: "nixos".into(),
            ..guest.clone()
        };
        assert_eq!(
            batch.plans,
            [
                BatchPlan {
                    path: root.path().join("one.toml"),
                    guest,
                },
                BatchPlan {
                    path: root.path().join("two.toml"),
                    guest: two,
                },
                BatchPlan {
                    path: root.path().join("three.toml"),
                    guest: three,
                },
            ]
        );
        let evidence = root.path().join("evidence");
        let modules: Vec<_> = (batch.plans.iter())
            .map(|plan| batch.setup.run(plan, &guests, &evidence).unwrap().module)
            .collect();
        let kernel_module = Some(guests.kernels["k7_2"].module.clone());
        assert_eq!(modules, [kernel_module.clone(), kernel_module, None]);
    }

    #[test]
    fn a_batch_takes_the_plans_that_it_runs_and_names_the_others_in_their_order() {
        let root = tempfile::tempdir().unwrap();
        let setup = setup(root.path());
        let plan_files = plan_files(root.path(), &["one.toml", "two.toml", "three.toml"]);
        let tools = BatchTools::in_root(root.path());
        let mut seen = 0;
        let (batch, left) = (tools.batch_of(&setup, &plan_files, |_| {
            seen += 1;
            seen == 2
        }))
        .unwrap();
        let taken: Vec<_> = batch.plans.iter().map(|plan| plan.path.clone()).collect();
        assert_eq!(taken, [root.path().join("two.toml")]);
        assert_eq!(
            left,
            [root.path().join("one.toml"), root.path().join("three.toml")]
        );
    }
}
