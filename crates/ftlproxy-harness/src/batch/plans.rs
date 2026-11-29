// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use ftlproxy_plan::Plan;

use super::error::BatchError;
use super::file::BatchPlan;
use super::settings::PlanSettings;
use super::sources::BatchSources;
use crate::guests::Guests;
use crate::run::Setup;

#[derive(clap::Args)]
pub(super) struct PlanFiles {
    /// A plan of the batch, by its path in the repository, such as `tests/plans/exec.toml`, which
    /// the batch reads from the batch sources. Repeatable; the plans run in the order given.
    #[arg(long = "plan", required = true)]
    pub(super) plans: Vec<PathBuf>,
    /// A TOML file that changes the guest settings of single plans. Each such plan has a table
    /// named by its file name, which can set `closure`, `memory`, `cpus` and `params`.
    /// The table of `params` gives the values of the parameters of the plan by name, in place of
    /// the `--param` values.
    #[arg(long)]
    pub(super) plan_settings: Option<PathBuf>,
}

impl PlanFiles {
    pub(super) fn check(
        &self,
        sources: &BatchSources,
        setup: &Setup,
        guests: &Guests,
    ) -> Result<Vec<(BatchPlan, Plan)>, BatchError> {
        if let Some(executor) = (setup.executor.as_ref()).filter(|executor| executor.is_remote()) {
            return Err(BatchError::RemoteExecutor(executor.clone()));
        }
        let settings = self.read_plan_settings()?;
        let mut names = BTreeSet::new();
        let mut plans = Vec::new();
        for plan in &self.plans {
            let name = plan
                .file_name()
                .ok_or_else(|| BatchError::PlanUnnamed(plan.clone()))?;
            if !names.insert(name) {
                return Err(BatchError::PlanNameTaken { name: name.into() });
            }
            let plan_setup = Setup {
                guest: settings.of(name, &setup.guest),
                ..setup.clone()
            };
            let _guest =
                plan_setup
                    .guest_to_boot(guests)
                    .map_err(|source| BatchError::GuestUnbootable {
                        plan: plan.clone(),
                        source,
                    })?;
            let guest = plan_setup.guest;
            let path = sources.file(plan)?;
            let text = fs::read_to_string(&path).map_err(|source| BatchError::PlanUnreadable {
                plan: path.clone(),
                source,
            })?;
            let parsed = Plan::parse_with(&text, &guest.arguments).map_err(|source| {
                BatchError::PlanInvalid {
                    plan: path.clone(),
                    source,
                }
            })?;
            plans.push((BatchPlan { path, guest }, parsed));
        }
        let unknown = (settings.plans()).find(|name| !names.contains(OsStr::new(name)));
        if let (Some(file), Some(name)) = (&self.plan_settings, unknown) {
            return Err(BatchError::SettingsOfNoPlan {
                file: file.clone(),
                name: name.to_owned(),
            });
        }
        Ok(plans)
    }

    fn read_plan_settings(&self) -> Result<PlanSettings, BatchError> {
        let Some(file) = &self.plan_settings else {
            return Ok(PlanSettings::default());
        };
        let text = fs::read_to_string(file).map_err(|source| BatchError::SettingsUnreadable {
            file: file.clone(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| BatchError::SettingsInvalid {
            file: file.clone(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ftlproxy_exec::Source;
    use ftlproxy_residency::ResidencyKind;

    use super::*;
    use crate::batch::fixtures::{plan_files, setup, sources, store, write};
    use crate::booted::{GuestUnbootable, NoGuestToBoot};
    use crate::guests::{ManifestGuest, MissingFromManifest};

    #[test]
    fn a_batch_with_a_remote_executor_a_broken_plan_or_two_plans_of_one_name_cannot_run() {
        let root = tempfile::tempdir().unwrap();
        let guests = store(root.path());
        let sources = sources(root.path());
        let mut setup = setup(root.path());
        let mut files = plan_files(root.path(), &["one.toml", "other/one.toml"]);
        let twice = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&twice, Some(BatchError::PlanNameTaken { name }) if name == "one.toml"),
            "{twice:?}"
        );
        let broken = root.path().join("broken.toml");
        write(&broken, "[[step]]\nname = 1\n");
        files.plans = vec!["one.toml".into(), "broken.toml".into()];
        let invalid = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&invalid, Some(BatchError::PlanInvalid { plan, .. }) if *plan == broken),
            "{invalid:?}"
        );
        files.plans = vec!["one.toml".into()];
        let remote: Source = "vsock:2:22598".parse().unwrap();
        setup.executor = Some(remote.clone());
        let remote_error = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&remote_error, Some(BatchError::RemoteExecutor(executor)) if *executor == remote),
            "{remote_error:?}"
        );
    }

    #[test]
    fn plan_settings_of_a_missing_closure_or_of_no_plan_cannot_run() {
        let root = tempfile::tempdir().unwrap();
        let guests = store(root.path());
        let sources = sources(root.path());
        let mut setup = setup(root.path());
        let mut files = plan_files(root.path(), &["one.toml", "two.toml"]);
        let settings = root.path().join("settings.toml");
        files.plan_settings = Some(settings.clone());
        write(&settings, "[\"two.toml\"]\nclosure = \"media\"\n");
        let missing = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(
                &missing,
                Some(BatchError::GuestUnbootable {
                    plan,
                    source: NoGuestToBoot::NotInManifest(MissingFromManifest::Closure(closure)),
                }) if *plan == Path::new("two.toml") && closure == "media"
            ),
            "{missing:?}"
        );
        write(&settings, "[\"three.toml\"]\ncpus = 2\n");
        let unknown = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&unknown, Some(BatchError::SettingsOfNoPlan { name, .. }) if name == "three.toml"),
            "{unknown:?}"
        );
        write(&settings, "[\"two.toml\"]\ngpus = 2\n");
        let invalid = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&invalid, Some(BatchError::SettingsInvalid { file, .. }) if *file == settings),
            "{invalid:?}"
        );
        write(&settings, "[\"two.toml\"]\nparams = { width = \"320\" }\n");
        let arguments = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(&arguments, Some(BatchError::PlanInvalid { plan, .. }) if *plan == root.path().join("two.toml")),
            "{arguments:?}"
        );
        setup.kernel = "k7_9".into();
        let kernel = files.check(&sources, &setup, &guests).err();
        assert!(
            matches!(
                &kernel,
                Some(BatchError::GuestUnbootable {
                    plan,
                    source: NoGuestToBoot::NotInManifest(MissingFromManifest::Kernel(kernel)),
                }) if *plan == Path::new("one.toml") && kernel == "k7_9"
            ),
            "{kernel:?}"
        );
    }

    #[test]
    fn a_nixos_plan_under_the_copying_residency_or_without_a_system_for_the_kernel_cannot_run() {
        let root = tempfile::tempdir().unwrap();
        let mut guests = store(root.path());
        let sources = sources(root.path());
        let mut setup = setup(root.path());
        let mut files = plan_files(root.path(), &["one.toml", "two.toml"]);
        let settings = root.path().join("settings.toml");
        write(&settings, "[\"two.toml\"]\nclosure = \"nixos\"\n");
        files.plan_settings = Some(settings);
        let refusal = |guests: &Guests, setup: &Setup| match files.check(&sources, setup, guests) {
            Err(BatchError::GuestUnbootable { plan, source }) if plan == Path::new("two.toml") => {
                source
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            refusal(&guests, &setup),
            NoGuestToBoot::Unbootable(GuestUnbootable::NixosSystemCopying {
                closure: "nixos".into()
            })
        );
        setup.residency = ResidencyKind::Direct;
        let Some(ManifestGuest::Nixos { systems }) = guests.closures.get_mut("nixos") else {
            panic!("the store has the NixOS system nixos");
        };
        systems.clear();
        assert_eq!(
            refusal(&guests, &setup),
            NoGuestToBoot::NotInManifest(MissingFromManifest::NixosKernel {
                closure: "nixos".into(),
                kernel: "k7_2".into()
            })
        );
    }
}
