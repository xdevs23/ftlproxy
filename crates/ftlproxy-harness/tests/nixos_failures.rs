// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use ftlproxy_plan::BootRecord;
use serde::Deserialize;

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

#[derive(Deserialize)]
struct Verdict {
    outcome: Outcome,
    findings: Vec<Finding>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Failed,
    Incomplete,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", tag = "finding")]
enum Finding {
    PlanNotStarted(BootRecord),
    StepFailed {
        step: String,
    },
    FatalLine {
        line: String,
    },
    #[serde(other)]
    Other,
}

fn check(
    kernel: &str,
    closure: &str,
    plan: &Plan,
    outcome: Outcome,
    expected: impl Fn(&[Finding]) -> bool,
) {
    let dir = tempfile::Builder::new()
        .prefix(&format!("nixos-failures-{kernel}-{closure}-"))
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
        .keep();
    let plan_file = dir.join(format!("{}.toml", plan.name));
    fs::write(&plan_file, plan.toml).unwrap();
    let evidence = dir.join("evidence");
    let status = Command::new(env!("CARGO_BIN_EXE_ftlproxy-harness"))
        .args(["run", "--kernel", kernel, "--closure", closure, "--plan"])
        .arg(&plan_file)
        .args(["--residency", "direct", "--evidence"])
        .arg(&evidence)
        .args(["--memory", "2048", "--cpus", "4"])
        .status()
        .unwrap();
    let case = format!("{closure} on {kernel}, evidence in {}", evidence.display());
    assert_ne!(status.code(), Some(2), "{case}: the harness could not run");
    let verdict = read_verdict(&evidence);
    assert_eq!(verdict.outcome, outcome, "{case}: {:?}", verdict.findings);
    assert!(
        expected(&verdict.findings),
        "{case}: {:?}",
        verdict.findings
    );
}

fn read_verdict(evidence: &Path) -> Verdict {
    let runs: Vec<_> = fs::read_dir(evidence).unwrap().collect();
    let [Ok(run)] = runs.as_slice() else {
        panic!("{} holds one run directory: {runs:?}", evidence.display());
    };
    serde_json::from_slice(&fs::read(run.path().join("verdict.json")).unwrap()).unwrap()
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
