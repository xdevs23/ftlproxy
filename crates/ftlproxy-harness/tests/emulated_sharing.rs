// SPDX-License-Identifier: GPL-3.0-only

mod guest_run;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use guest_run::{Finding, GuestRun, Outcome};

#[derive(Deserialize)]
struct Manifest {
    kernels: BTreeMap<String, Kernel>,
}

#[derive(Deserialize)]
struct Kernel {
    module: PathBuf,
}

fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn check(run: &GuestRun<'_>) {
    let (verdict, evidence) = run.run(&repository("tests/plans/sharing.toml"));
    let case = format!(
        "{} with {} residency on {}, evidence in {}",
        run.closure,
        run.residency,
        run.kernel,
        evidence.display()
    );
    assert_eq!(
        (verdict.outcome, verdict.findings.as_slice()),
        (Outcome::Incomplete, [Finding::Emulated].as_slice()),
        "{case}: every step passes, and only the emulated device leaves the run incomplete"
    );
}

#[test]
fn files_and_processes_of_a_guest_share_objects_through_the_module_and_the_emulated_executor() {
    let manifest = env::var_os("FTLPROXY_GUESTS")
        .expect("FTLPROXY_GUESTS names the manifest host-guests-sharing");
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let snapshot = repository("tests/snapshots/small-vram.json");
    let executor = format!("emulated:{}", snapshot.display());
    for (kernel, Kernel { module }) in &manifest.kernels {
        check(&GuestRun {
            kernel,
            closure: "base",
            module: Some(module),
            residency: "mirrored",
            executor: Some(&executor),
        });
        check(&GuestRun {
            kernel,
            closure: "nixos",
            module: None,
            residency: "direct",
            executor: Some(&executor),
        });
    }
}
