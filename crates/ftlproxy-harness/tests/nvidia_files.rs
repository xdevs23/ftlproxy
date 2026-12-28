// SPDX-License-Identifier: GPL-3.0-only

mod guest_manifest;
mod guest_run;

use guest_manifest::{Kernel, Manifest, repository};
use guest_run::{GuestRun, Outcome};

#[test]
fn a_guest_calls_the_device_files_of_nvidia_open_through_the_module_on_a_replayed_host() {
    let manifest = Manifest::read("host-guests-sharing");
    let snapshot = repository("tests/snapshots/nvidia.json");
    let executor = format!("snapshot:{}", snapshot.display());
    for (kernel, Kernel { module }) in &manifest.kernels {
        let run = GuestRun {
            kernel,
            closure: "base",
            module: Some(module),
            residency: "mirrored",
            executor: Some(&executor),
        };
        let (verdict, evidence) = run.run(&repository("tests/plans/nvidia-files.toml"));
        assert_eq!(
            (verdict.outcome, verdict.findings.as_slice()),
            (Outcome::Passed, [].as_slice()),
            "base on {kernel}, evidence in {}",
            evidence.display()
        );
    }
}
