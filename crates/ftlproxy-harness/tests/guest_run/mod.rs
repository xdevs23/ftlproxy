// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ftlproxy_plan::BootRecord;
use serde::Deserialize;

pub(crate) struct GuestRun<'a> {
    pub(crate) kernel: &'a str,
    pub(crate) closure: &'a str,
    pub(crate) module: Option<&'a Path>,
    pub(crate) residency: &'a str,
    pub(crate) executor: Option<&'a str>,
}

#[derive(Deserialize)]
pub(crate) struct Verdict {
    pub(crate) outcome: Outcome,
    pub(crate) findings: Vec<Finding>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Passed,
    Failed,
    Incomplete,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", tag = "finding")]
pub(crate) enum Finding {
    PlanNotStarted(BootRecord),
    StepFailed {
        step: String,
    },
    FatalLine {
        line: String,
    },
    Emulated,
    #[serde(other)]
    Other,
}

impl GuestRun<'_> {
    pub(crate) fn run(&self, plan: &Path) -> (Verdict, PathBuf) {
        let prefix = format!("{}-{}-{}-", self.kernel, self.closure, self.residency);
        let dir = tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap()
            .keep();
        let evidence = dir.join("evidence");
        let mut harness = Command::new(env!("CARGO_BIN_EXE_ftlproxy-harness"));
        let _common = harness
            .args([
                "run",
                "--kernel",
                self.kernel,
                "--closure",
                self.closure,
                "--plan",
            ])
            .arg(plan)
            .args(["--residency", self.residency, "--evidence"])
            .arg(&evidence)
            .args(["--memory", "2048", "--cpus", "4"]);
        if let Some(module) = self.module {
            let _module = harness.arg("--module").arg(module);
        }
        if let Some(executor) = self.executor {
            let _executor = harness.args(["--executor", executor]);
        }
        let status = harness.status().unwrap();
        assert_ne!(
            status.code(),
            Some(2),
            "{} on {}, evidence in {}: the harness could not run",
            self.closure,
            self.kernel,
            evidence.display()
        );
        (read_verdict(&evidence), evidence)
    }
}

fn read_verdict(evidence: &Path) -> Verdict {
    let runs: Vec<_> = fs::read_dir(evidence).unwrap().collect();
    let [Ok(run)] = runs.as_slice() else {
        panic!("{} holds one run directory: {runs:?}", evidence.display());
    };
    serde_json::from_slice(&fs::read(run.path().join("verdict.json")).unwrap()).unwrap()
}
