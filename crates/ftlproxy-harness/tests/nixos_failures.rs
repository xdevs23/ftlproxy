// SPDX-License-Identifier: GPL-3.0-only

mod guest_run;

use std::collections::BTreeMap;
use std::env;
use std::fs;

use serde::Deserialize;

use guest_run::{Finding, GuestRun, Outcome};

const PASSING: Plan = Plan {
    name: "passing",
    toml: "[[step]]\nname = \"true\"\naction.run = { command = [\"true\"] }\n",
};

const FAILING: Plan = Plan {
    name: "failing",
    toml: "[[step]]\nname = \"false\"\naction.run = { command = [\"false\"] }\n",
};

struct Plan {
    name: &'static str,
    toml: &'static str,
}

#[derive(Deserialize)]
struct Manifest {
    kernels: BTreeMap<String, serde_json::Value>,
}

fn check(
    kernel: &str,
    closure: &str,
    plan: &Plan,
    outcome: Outcome,
    expected: impl Fn(&[Finding]) -> bool,
) {
    let plans = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let plan_file = plans.path().join(format!("{}.toml", plan.name));
    fs::write(&plan_file, plan.toml).unwrap();
    let run = GuestRun {
        kernel,
        closure,
        module: None,
        residency: "direct",
        executor: None,
    };
    let (verdict, evidence) = run.run(&plan_file);
    let case = format!("{closure} on {kernel}, evidence in {}", evidence.display());
    assert_eq!(verdict.outcome, outcome, "{case}: {:?}", verdict.findings);
    assert!(
        expected(&verdict.findings),
        "{case}: {:?}",
        verdict.findings
    );
}

#[test]
fn a_nixos_guest_whose_boot_breaks_ends_with_a_verdict_that_names_how() {
    let manifest = env::var_os("FTLPROXY_GUESTS")
        .expect("FTLPROXY_GUESTS names the manifest host-guests-nixos-failures");
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    for kernel in manifest.kernels.keys() {
        check(kernel, "nixos", &PASSING, Outcome::Passed, <[_]>::is_empty);
        check(kernel, "nixos", &FAILING, Outcome::Failed, |findings| {
            findings
                == [Finding::StepFailed {
                    step: "false".into(),
                }]
        });
        check(
            kernel,
            "plan-requires-missing-unit",
            &PASSING,
            Outcome::Failed,
            |findings| matches!(findings, [Finding::PlanNotStarted(boot)] if boot.failed_units.is_empty() && boot.missing_dependencies == ["ftlproxy-missing.service"]),
        );
        check(
            kernel,
            "plan-requires-unit-that-requires-missing-unit",
            &PASSING,
            Outcome::Failed,
            |findings| matches!(findings, [Finding::PlanNotStarted(boot)] if boot.failed_units.is_empty() && boot.missing_dependencies == ["ftlproxy-missing.service"]),
        );
        check(
            kernel,
            "share-tag-missing",
            &PASSING,
            Outcome::Failed,
            |findings| matches!(findings, [Finding::PlanNotStarted(boot)] if boot.failed_units.iter().any(|unit| unit == "missing.mount")),
        );
        check(
            kernel,
            "initrd-mount-fails",
            &PASSING,
            Outcome::Failed,
            |findings| {
                findings.iter().any(
                    |finding| matches!(finding, Finding::FatalLine { line } if line.contains("Kernel panic")),
                )
            },
        );
    }
}
