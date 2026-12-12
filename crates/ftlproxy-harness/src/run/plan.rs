// SPDX-License-Identifier: GPL-3.0-only

use std::fs;

use ftlproxy_core::driver::Driver;
use ftlproxy_host_driver::pick_vendor;
use ftlproxy_plan::{Plan, Record, Requirement, Step};
use ftlproxy_vendors_host::Vendor;

use super::{CollectError, Run};
use crate::console::Skipped;

impl Run {
    pub(super) fn read_plan(&self) -> Result<(String, Plan), CollectError> {
        let text =
            fs::read_to_string(&self.plan).map_err(|source| CollectError::PlanUnreadable {
                plan: self.plan.clone(),
                source,
            })?;
        let mut plan = Plan::parse_with(&text, &self.setup.guest.arguments).map_err(|source| {
            CollectError::PlanInvalid {
                plan: self.plan.clone(),
                source,
            }
        })?;
        let unserved = (plan.drivers.iter())
            .find_map(|driver| pick_vendor(driver.as_bytes(), Vendor::from_drm_name).err());
        if let Some(source) = unserved {
            return Err(CollectError::PlanDriverUnserved {
                plan: self.plan.clone(),
                source,
            });
        }
        plan.fill_driver_ioctls(|driver| {
            Vendor::from_drm_name(driver.as_bytes()).map(|vendor| vendor.commands())
        })
        .map_err(|source| CollectError::DriverIoctlsUnknown {
            plan: self.plan.clone(),
            source,
        })?;
        Ok((text, plan))
    }
}

pub(super) fn skip(plan: &mut Plan, satisfied: &[Requirement]) -> Vec<Skipped> {
    let runs = |step: &Step| {
        step.requires
            .iter()
            .all(|needed| satisfied.contains(needed))
    };
    let skipped = plan.steps.iter().filter(|step| !runs(step));
    let skipped = skipped.map(Skipped::of).collect();
    plan.steps.retain(runs);
    skipped
}

pub(super) fn releases_hello(plan: &Plan, record: &Record) -> bool {
    plan.steps
        .iter()
        .any(|step| step.name == record.step && step.releases_hello())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ftlproxy_plan::Action;

    use super::super::fixtures::run;
    use super::*;

    #[test]
    fn a_run_skips_the_steps_whose_requirements_it_lacks() {
        let text = r#"
            [[step]]
            name = "always"
            action.syncobj = "/dev/null"

            [[step]]
            name = "with replies"
            requires = ["replies"]
            action.syncobj = "/dev/null"
        "#;
        let mut plan = Plan::parse(text).unwrap();
        assert_eq!(skip(&mut plan, &[Requirement::Replies]), []);
        assert_eq!(plan.steps.len(), 2);
        let skipped = skip(&mut plan, &[]);
        let names: Vec<&str> = plan.steps.iter().map(|step| step.name.as_str()).collect();
        assert_eq!(names, ["always"]);
        assert_eq!(
            skipped,
            [Skipped {
                step: "with replies".into(),
                requires: vec![Requirement::Replies],
            }]
        );
    }

    fn read_plan(dir: &Path, text: &str) -> Result<(String, Plan), CollectError> {
        let mut run = run(None, None);
        run.plan = dir.join("plan.toml");
        fs::write(&run.plan, text).unwrap();
        run.read_plan()
    }

    fn plan_of_driver(driver: &str) -> String {
        format!(
            r#"
            [[step]]
            name = "ioctls"
            action.drm_ioctls = {{ node = "/dev/null", errno = 22, driver = "{driver}" }}
            "#
        )
    }

    #[test]
    fn a_run_fills_in_the_ioctls_of_a_driver_from_the_table_of_its_vendor() {
        let dir = tempfile::tempdir().unwrap();
        let (_, plan) = read_plan(dir.path(), &plan_of_driver("xe")).unwrap();
        let Action::DrmIoctls(drm) = &plan.steps[0].action else {
            panic!("the step issues ioctls");
        };
        let filled: Vec<_> = (drm.commands.as_deref().unwrap().iter())
            .map(|command| (command.name.as_str(), command.cmd))
            .collect();
        let table = Vendor::from_drm_name(b"xe").unwrap().commands();
        let listed: Vec<_> = (table.iter().flatten())
            .map(|ioctl| (ioctl.name.to_str().unwrap(), ioctl.cmd))
            .collect();
        assert_eq!(filled, listed);
    }

    #[test]
    fn a_run_refuses_a_driver_that_no_vendor_serves_and_names_its_plan() {
        let dir = tempfile::tempdir().unwrap();
        let error = read_plan(dir.path(), &plan_of_driver("other")).unwrap_err();
        let plan = dir.path().join("plan.toml");
        assert!(
            matches!(&error, CollectError::DriverIoctlsUnknown { plan: named, .. } if *named == plan),
            "{error:?}"
        );
    }

    #[test]
    fn the_record_of_a_release_step_releases_hello() {
        let plan = Plan::parse(
            r#"
            hello = "delayed"

            [[step]]
            name = "release"
            action = "release_hello"

            [[step]]
            name = "presented"
            action = "presented_device"
            "#,
        )
        .unwrap();
        let record = |step: &str, ok| Record {
            step: step.into(),
            ok,
        };
        assert!(releases_hello(&plan, &record("release", true)));
        assert!(releases_hello(&plan, &record("release", false)));
        assert!(!releases_hello(&plan, &record("presented", true)));
        assert!(!releases_hello(&plan, &record("other", true)));
    }
}
