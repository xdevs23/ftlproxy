// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::EngineClass;
use ftlproxy_log::{ObjectBytes, Requested};

use super::*;
use crate::Value;

fn counted(class: EngineClass) -> CountedClass {
    CountedClass::try_from(class).unwrap()
}

#[test]
fn a_plan_with_its_identity_survives_toml() {
    let mut plan = Plan::parse(
        r#"
        [[step]]
        name = "vulkaninfo"
        requires = ["replies"]
        action.run = { command = ["vulkaninfo"], stderr = ['(?<vendor>\w+)'] }

        [[step]]
        name = "transport"
        action = "transport_device"
        "#,
    )
    .unwrap();
    assert_eq!(plan.steps[0].requires, [Requirement::Replies]);
    plan.identity = Some(Identity {
        vendor: 0x1234,
        device: 0xabcd,
        revision: 0,
        class: 0x03_00_00,
        subsystem_vendor: 0x1234,
        subsystem_device: 0x1100,
        driver: "stub".into(),
        driver_desc: "Stub Graphics".into(),
        driver_major: 1,
        driver_minor: 1,
        driver_patch: 0,
    });
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.identity, plan.identity);
    assert_eq!(written.steps.len(), 2);
    assert_eq!(written.steps[0].requires, plan.steps[0].requires);
    assert!(matches!(written.steps[1].action, Action::TransportDevice));
}

#[test]
fn plan_refuses_a_group_or_pointer_that_names_no_identity_field() {
    let step = |run: &str| format!("[[step]]\nname = \"s\"\naction.run = {run}\n");
    assert!(Plan::parse(&step(r#"{ command = ["x"], stdout = ['(?<vendor>\w+)'] }"#)).is_ok());
    assert!(Plan::parse(&step(r#"{ command = ["x"], stdout = ['(?<date>\w+)'] }"#)).is_err());
    assert!(
        Plan::parse(&step(
            r#"{ command = ["x"], identity = { "/a" = "date" } }"#
        ))
        .is_err()
    );
    assert!(Plan::parse(&step(r#"{ command = ["x"], stdout = ['('] }"#)).is_err());
}

#[test]
fn the_error_of_a_plan_with_a_broken_pattern_has_the_reason_of_the_regex() {
    let error =
        Plan::parse("[[step]]\nname = \"s\"\naction.run = { command = [\"x\"], stdout = ['('] }\n")
            .unwrap_err();
    let refused = crate::Pattern::new("(").unwrap_err();
    let reason = std::error::Error::source(&refused).unwrap();
    assert!(
        error
            .to_string()
            .contains(&format!("\"(\" is not a pattern: {reason}")),
        "{error}"
    );
}

#[test]
fn a_plan_that_holds_hello_releases_it_in_steps() {
    let text = r#"
        hello = "delayed"

        [[step]]
        name = "transport"
        action = "transport_device"

        [[step]]
        name = "release"
        action = "release_hello"

        [[step]]
        name = "presented"
        action = "presented_device"
        kernel_log = ['ftlproxy: virtio\d+ #\d+: Hello']
        "#;
    let plan = Plan::parse(text).unwrap();
    assert_eq!(plan.hello, Hello::Delayed);
    let releases: Vec<bool> = plan.steps.iter().map(Step::releases_hello).collect();
    assert_eq!(releases, [false, true, false]);
    assert!(matches!(plan.steps[2].action, Action::PresentedDevice));
    assert_eq!(plan.steps[2].kernel_log.len(), 1);
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.hello, Hello::Delayed);
    let answered = text.replace(r#"hello = "delayed""#, "");
    assert!(Plan::parse(&answered).is_err());
    assert_eq!(
        Plan::parse(&answered.replace("release_hello", "transport_device"))
            .unwrap()
            .hello,
        Hello::Answered
    );
}

#[test]
fn a_plan_acts_on_the_vm_around_the_calls_of_an_ioctl() {
    let text = r#"
        drivers = ["stub"]

        [[around_call]]
        call = 0x45
        vm = "stop_and_continue"

        [[step]]
        name = "transport"
        action = "transport_device"
        "#;
    let plan = Plan::parse(text).unwrap();
    let around = [AroundCall {
        call: 0x45,
        vm: VmAction::StopAndContinue,
    }];
    assert_eq!(plan.around_calls, around);
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.around_calls, around);
    let twice = text.replace(
        "[[step]]",
        "[[around_call]]\ncall = 0x45\nvm = \"stop_and_continue\"\n\n[[step]]",
    );
    assert!(Plan::parse(&twice).is_err(), "one ioctl, two actions");
}

#[test]
fn a_step_fills_its_placeholders_with_the_values_found() {
    let plan = Plan::parse(
        r#"
        [[step]]
        name = "rescan"
        hold_open = ["/dev/dri/by-path/pci-{presented}-render"]
        absent = ["/sys/bus/pci/devices/{presented}"]
        exists = ["/sys/bus/pci/devices/{transport}"]
        kernel_log = ['ftlproxy {presented}: presents']
        [step.action.run]
        command = ["lspci", "-s", "{presented}"]
        stdout = ['^{presented} ']
        json = { "/{presented}/domain" = 1, "/devices" = [{ address = "{presented}" }] }
        identity = { "/{presented}/vendor" = "vendor" }
        json_matches = { "/{presented}/name" = '^{presented}$' }
        json_files = ["/{presented}/file"]
        "#,
    )
    .unwrap();
    let step = &plan.steps[0];
    let mut values = Values::default();
    assert!(step.fill(&values).is_err());
    values
        .record(Value::Transport, "0000:00:03.0".into())
        .unwrap();
    values
        .record(Value::Presented, "0001:00:00.0".into())
        .unwrap();
    let filled = step.fill(&values).unwrap();
    assert_eq!(
        filled.hold_open,
        [PathBuf::from("/dev/dri/by-path/pci-0001:00:00.0-render")]
    );
    assert_eq!(
        filled.absent,
        [PathBuf::from("/sys/bus/pci/devices/0001:00:00.0")]
    );
    assert_eq!(
        filled.exists,
        [PathBuf::from("/sys/bus/pci/devices/0000:00:03.0")]
    );
    let Action::Run(run) = &filled.action else {
        panic!("the step runs a command");
    };
    assert_eq!(run.command, ["lspci", "-s", "0001:00:00.0"]);
    assert_eq!(run.json["/0001:00:00.0/domain"], 1);
    assert_eq!(run.json["/devices"][0]["address"], "0001:00:00.0");
    assert!(run.identity.contains_key("/0001:00:00.0/vendor"));
    let name = &run.json_matches["/0001:00:00.0/name"];
    assert!(name.find("0001:00:00.0").is_some());
    assert!(name.find("0001:00:00x0").is_none());
    assert_eq!(run.json_files, ["/0001:00:00.0/file"]);
    assert!(run.stdout[0].find("0001:00:00.0 VGA").is_some());
    assert!(run.stdout[0].find("0001:00:00x0 VGA").is_none());
    assert!(
        filled.kernel_log[0]
            .find("ftlproxy 0001:00:00.0: presents")
            .is_some()
    );
    assert!(plan.to_toml().unwrap().contains("{presented}"));
}

#[test]
fn a_plan_with_parameters_reads_its_arguments_into_its_steps() {
    let text = r#"
        parameters = { samples = "integer" }

        [[step]]
        name = "render {samples}"
        exists = ["/out/{samples}.png"]
        action.run = { command = ["render", "--samples", "{samples}", "{presented}"] }
        "#;
    assert!(
        Plan::parse(text).is_err(),
        "a parameter without an argument"
    );
    let plan = Plan::parse_with(text, &["samples=4".parse().unwrap()]).unwrap();
    assert_eq!(plan.steps[0].name, "render 4");
    assert_eq!(plan.steps[0].exists, [PathBuf::from("/out/4.png")]);
    let Action::Run(run) = &plan.steps[0].action else {
        panic!("the step runs a command");
    };
    assert_eq!(run.command, ["render", "--samples", "4", "{presented}"]);
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.steps[0].name, "render 4");
}

#[test]
fn the_relay_log_of_a_plan_survives_toml_with_the_engine_of_a_call() {
    let plan = Plan::parse(
        r#"
        drivers = ["stub"]

        [[relay_log]]
        event = "request"
        request = "write"
        bytes = [{ object = 1, offset = 4096, len = 4096 }]

        [[relay_log]]
        event = "call"
        nr = 0x45

        [[relay_log]]
        event = "call"
        nr = 0x49
        engine = "video_decode"

        [[step]]
        name = "transport"
        action = "transport_device"
        relay_log = [{ event = "session_closed" }]
        "#,
    )
    .unwrap();
    let bytes = ObjectBytes {
        object: 1,
        offset: 4096,
        len: 4096,
    };
    let written = Expected::Request(Requested::Write { bytes: vec![bytes] });
    assert_eq!(
        plan.relay_log,
        [
            written,
            Expected::Call {
                nr: 0x45,
                engine: None,
            },
            Expected::Call {
                nr: 0x49,
                engine: Some(EngineClass::VideoDecode),
            },
        ]
    );
    assert_eq!(plan.steps[0].relay_log, [Expected::SessionClosed]);
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.relay_log, plan.relay_log);
    assert_eq!(written.steps[0].relay_log, plan.steps[0].relay_log);
}

#[test]
fn the_busy_engines_of_a_plan_and_its_steps_survive_toml_and_filling() {
    let plan = Plan::parse(
        r#"
        busy_engines = ["render"]

        [[step]]
        name = "decode"
        action = "presented_device"
        busy_engines = ["video_decode", "video_enhance"]

        [[step]]
        name = "nodes"
        action.run = { command = ["udevadm"] }
        "#,
    )
    .unwrap();
    let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
    assert_eq!(written.busy_engines, [counted(EngineClass::Render)]);
    let filled = written.steps[0].fill(&Values::default()).unwrap();
    assert_eq!(
        filled.busy_engines,
        [
            counted(EngineClass::VideoDecode),
            counted(EngineClass::VideoEnhance)
        ]
    );
    assert_eq!(written.steps[1].busy_engines, []);
    assert!(
        Plan::parse(
            "busy_engines = [\"video\"]\n[[step]]\nname = \"s\"\naction = \"presented_device\"\n"
        )
        .is_err()
    );
}

#[test]
fn a_plan_cannot_require_a_class_without_a_counter_to_be_busy() {
    for class in ["\"vm_bind\"", "{ unknown = 9 }"] {
        let plan = format!(
            "busy_engines = [{class}]\n[[step]]\nname = \"s\"\naction = \"presented_device\"\n"
        );
        assert!(Plan::parse(&plan).is_err(), "{class}");
    }
}

#[test]
fn the_error_for_a_class_without_a_counter_contains_the_class_and_the_rule() {
    let step = "[[step]]\nname = \"s\"\naction = \"presented_device\"\n";
    let on_plan = |class| format!("busy_engines = [\"{class}\"]\n{step}");
    let on_step = |class| format!("{step}busy_engines = [\"{class}\"]\n");
    for plan in [on_plan("render"), on_step("render")] {
        assert!(Plan::parse(&plan).is_ok(), "{plan}");
    }
    for plan in [on_plan("vm_bind"), on_step("vm_bind")] {
        let error = Plan::parse(&plan).unwrap_err().to_string();
        assert!(error.contains("VmBind"), "{error}");
        assert!(error.contains("no counter of a driver reports"), "{error}");
    }
}

#[test]
fn direct_relay_log_alternatives_replace_the_copying_ones() {
    let mut plan = Plan::parse(
        r#"
        drivers = ["stub"]
        relay_log = [{ event = "call", nr = 0x41 }]
        direct_relay_log = [{ event = "call", nr = 0x45 }]
        [[step]]
        name = "transport"
        action = "transport_device"
        relay_log = [{ event = "call", nr = 0x09 }]
        direct_relay_log = [{ event = "session_closed" }]
        "#,
    )
    .unwrap();
    plan.use_direct_relay_logs();
    assert_eq!(
        plan.relay_log,
        [Expected::Call {
            nr: 0x45,
            engine: None,
        }]
    );
    assert_eq!(plan.steps[0].relay_log, [Expected::SessionClosed]);
    assert_eq!(plan.direct_relay_log, None);
    assert_eq!(plan.steps[0].direct_relay_log, None);
}

#[test]
fn a_plan_that_names_an_ioctl_number_lists_its_drivers() {
    let step = "[[step]]\nname = \"s\"\naction = \"transport_device\"\n";
    let step_event = format!("{step}relay_log = [{{ event = \"call\", nr = 0x49 }}]\n");
    let step_direct = format!("{step}direct_relay_log = [{{ event = \"call\", nr = 0x49 }}]\n");
    let caller_sized = "[[step]]\nname = \"s\"\naction.caller_sized_ioctl = \
                        { node = \"/dev/null\", nr = 0x49, argument = [], after = [] }\n";
    let naming = [
        format!("relay_log = [{{ event = \"call\", nr = 0x49 }}]\n{step}"),
        format!("direct_relay_log = [{{ event = \"call\", nr = 0x49 }}]\n{step}"),
        format!("[[around_call]]\ncall = 0x49\nvm = \"stop_and_continue\"\n{step}"),
        step_event,
        step_direct,
        caller_sized.to_owned(),
    ];
    for plan in naming {
        let error = Plan::parse(&plan).unwrap_err().to_string();
        assert!(error.contains("0x49"), "{error}");
        assert!(Plan::parse(&format!("drivers = [\"stub\"]\n{plan}")).is_ok());
    }
    let closed = format!("relay_log = [{{ event = \"session_closed\" }}]\n{step}");
    assert!(Plan::parse(&closed).is_ok(), "an event that names no ioctl");
}

#[test]
fn plan_refuses_two_steps_of_one_name() {
    let step = "[[step]]\nname = \"twice\"\naction.syncobj = \"/dev/null\"\n";
    assert!(Plan::parse(&format!("{step}{step}")).is_err());
}

#[test]
fn a_plan_runs_on_the_drivers_it_names_or_on_every_driver_without_them() {
    let step = "[[step]]\nname = \"s\"\naction = \"transport_device\"\n";
    let named = Plan::parse(&format!("drivers = [\"first\", \"second\"]\n{step}")).unwrap();
    assert_eq!(named.check_driver("second"), Ok(()));
    assert_eq!(
        named.check_driver("other"),
        Err(UnlistedDriver {
            driver: "other".into(),
            listed: BTreeSet::from(["first".into(), "second".into()]),
        })
    );
    assert_eq!(Plan::parse(step).unwrap().check_driver("other"), Ok(()));
    let written = Plan::parse(&named.to_toml().unwrap()).unwrap();
    assert_eq!(written.drivers, named.drivers);
}
