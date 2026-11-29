// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use ftlproxy_gltest::plan_contract_report;
use ftlproxy_plan::step::{Captured, check_output};
use ftlproxy_plan::{Action, Identity, Plan, Value, Values};

#[test]
fn opengl_reports_satisfy_their_plans() {
    let identity = Identity {
        vendor: 0x1234,
        device: 0xabcd,
        revision: 0,
        class: 0x0003_0000,
        subsystem_vendor: 0,
        subsystem_device: 0,
        driver: "stub".to_owned(),
        driver_desc: "Stub Graphics".to_owned(),
        driver_major: 1,
        driver_minor: 1,
        driver_patch: 0,
    };
    let plans = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/plans");
    for (file, renderer) in [
        ("opengl-iris.toml", "Mesa Intel(R) sample"),
        (
            "opengl-zink.toml",
            "zink Vulkan 1.4(sample (INTEL_OPEN_SOURCE_MESA))",
        ),
    ] {
        let path = plans.join(file);
        let plan = Plan::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        let step = (plan.steps.into_iter())
            .find(|step| step.name == "render")
            .unwrap();
        let mut values = Values::default();
        values
            .record(Value::Presented, "0001:00:00.0".to_owned())
            .unwrap();
        let step = step.fill(&values).unwrap();
        let Action::Run(run) = step.action else {
            panic!("{}: render is not a command", path.display());
        };
        let captured = Captured {
            status: Some(0),
            stdout: plan_contract_report(renderer),
            stderr: String::new(),
        };
        let failures = check_output(&run, Some(&identity), &captured);
        assert!(failures.is_empty(), "{}: {failures:?}", path.display());
    }
}
