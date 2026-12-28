// SPDX-License-Identifier: GPL-3.0-only

mod guest_manifest;
mod guest_run;

use guest_manifest::{Kernel, Manifest, repository};
use guest_run::{GuestRun, Outcome};

#[test]
fn the_spike_module_presents_its_device_and_runs_ioctls_whose_size_the_caller_sets() {
    let manifest = Manifest::read("host-guests-spike");
    for (kernel, Kernel { module }) in &manifest.kernels {
        let run = GuestRun {
            kernel,
            closure: "base",
            module: Some(module),
            residency: "mirrored",
            executor: None,
        };
        let (verdict, evidence) = run.run(&repository("tests/plans/spike.toml"));
        assert_eq!(
            (verdict.outcome, verdict.findings.as_slice()),
            (Outcome::Passed, [].as_slice()),
            "base on {kernel}, evidence in {}",
            evidence.display()
        );
    }
}
