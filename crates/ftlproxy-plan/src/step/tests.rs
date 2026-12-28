// SPDX-License-Identifier: GPL-3.0-only

use super::*;

fn failure_texts(failures: Vec<CheckFailure<'_>>) -> Vec<String> {
    texts(checks(failures))
}

fn run(text: &str) -> Run {
    let crate::Plan { mut steps, .. } =
        crate::Plan::parse(&format!("[[step]]\nname = \"s\"\naction.run = {text}\n")).unwrap();
    match steps.remove(0).action {
        Action::Run(run) => run,
        _ => unreachable!("the step runs a command"),
    }
}

#[test]
fn output_is_judged_by_status_patterns_and_pointers() {
    let run = run(
        r#"{ command = ["x"], status = 1, stdout = ['^  "a"', 'b'], json = { "/a/0" = "b" } }"#,
    );
    assert_eq!(
        failure_texts(check_output(
            &run,
            None,
            &captured(Some(1), "{\n  \"a\": [\"b\"]\n}", "")
        )),
        Vec::<String>::new()
    );
    let failures = check_output(&run, None, &captured(None, "{\"a\": [\"c\"]}", ""));
    assert_eq!(failures.len(), 4, "{failures:?}");
    assert_eq!(
        check_output(&run, None, &captured(Some(1), "a\nb", "")).len(),
        2
    );
}

fn captured(status: Option<i32>, stdout: &str, stderr: &str) -> Captured {
    Captured {
        status,
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

fn identity() -> Identity {
    Identity {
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
    }
}

#[test]
fn named_groups_and_identity_pointers_show_the_identity() {
    let run = run(
        r#"{ command = ["x"], stderr = ['GPU 0: (?<vendor>\w+):(?<device>\w+)'],
             identity = { "/driver" = "driver", "/major" = "driver_major" } }"#,
    );
    let stdout = r#"{ "driver": "stub", "major": 1 }"#;
    let identity = identity();
    let judge = |stdout, stderr| {
        failure_texts(check_output(
            &run,
            Some(&identity),
            &captured(Some(0), stdout, stderr),
        ))
    };
    assert_eq!(judge(stdout, "GPU 0: 1234:abcd"), Vec::<String>::new());
    let failures = judge(r#"{ "driver": "other" }"#, "GPU 0: 1234:0001");
    assert_eq!(failures.len(), 3, "{failures:?}");
    let failures = check_output(&run, None, &captured(Some(0), stdout, "GPU 0: 1234:abcd"));
    assert_eq!(failures.len(), 4, "{failures:?}");
}

#[test]
fn a_pattern_at_a_pointer_judges_the_string_there() {
    let run =
        run(r#"{ command = ["x"], json_matches = { "/gl/renderer" = '^Mesa (?<driver>\w+) ' } }"#);
    let identity = identity();
    let judge = |stdout| {
        failure_texts(check_output(
            &run,
            Some(&identity),
            &captured(Some(0), stdout, ""),
        ))
    };
    assert_eq!(
        judge(r#"{ "gl": { "renderer": "Mesa stub sample" } }"#),
        Vec::<String>::new()
    );
    for stdout in [
        r#"{ "gl": { "renderer": "Mesa other sample" } }"#,
        r#"{ "gl": { "renderer": "zink" } }"#,
        r#"{ "gl": { "renderer": 1 } }"#,
        r#"{ "gl": {} }"#,
    ] {
        assert_eq!(judge(stdout).len(), 1, "{stdout}");
    }
}

#[test]
fn a_command_runs_with_its_environment() {
    let run = run(
        r#"{ command = ["sh", "-c", 'printf %s "$FTLPROXY_LEVEL"'], stdout = ['^two words$'],
             env = { FTLPROXY_LEVEL = "two words" } }"#,
    );
    let (evidence, failures) = run_command(&run, None);
    assert!(failures.is_empty(), "{failures:?}");
    assert!(matches!(evidence, Evidence::Run(_)));
}

#[test]
fn pointers_read_the_json_file_that_the_command_wrote() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("report.json");
    let quoted = |text: &str| serde_json::to_string(text).unwrap();
    let script = format!(
        "echo not JSON; printf %s '{{\"a\": 1}}' > '{}'",
        file.display()
    );
    let run = run(&format!(
        "{{ command = [\"sh\", \"-c\", {script}], json = {{ \"/a\" = 1 }}, json_file = {file} }}",
        script = quoted(&script),
        file = quoted(&file.to_string_lossy()),
    ));
    let (_, failures) = run_command(&run, None);
    assert!(failures.is_empty(), "{failures:?}");
    let (_, failures) = run_command(&run, None);
    assert!(
        matches!(
            failures.as_slice(),
            [StepFailure::JsonFileBeforeCommand(path)] if *path == file
        ),
        "{failures:?}"
    );
}

#[test]
fn paths_in_the_output_must_exist() {
    let run = run(r#"{ command = ["x"], json_files = ["/file", "/items/*/file"] }"#);
    let judge = |stdout| failure_texts(check_output(&run, None, &captured(Some(0), stdout, "")));
    let stdout = r#"{ "file": "/", "items": [{ "file": "/" }, { "file": null }] }"#;
    assert_eq!(judge(stdout), Vec::<String>::new());
    let stdout = r#"{ "file": 1, "items": [{ "file": "/ftlproxy-absent" }] }"#;
    assert_eq!(
        judge(stdout),
        [
            "/file is 1, expected a path",
            "/ftlproxy-absent at /items/*/file does not exist"
        ]
    );
    assert_eq!(
        judge(r#"{ "items": {} }"#),
        [
            "/file is absent, expected a path",
            "/items/*/file is absent, expected a path"
        ]
    );
}

#[test]
fn paths_are_judged_by_their_existence() {
    let paths = ["/", "/ftlproxy-absent"];
    assert_eq!(
        failure_texts(Expect::Present.failures(&paths)),
        ["/ftlproxy-absent does not exist"]
    );
    assert_eq!(failure_texts(Expect::Absent.failures(&paths)), ["/ exists"]);
}

#[test]
fn the_record_of_a_step_has_the_text_of_each_failure() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");
    let written = directory.path().join("report.json");
    std::fs::write(&written, "{}").unwrap();
    let quoted = |path: &std::path::Path| serde_json::to_string(&path.to_string_lossy()).unwrap();
    let crate::Plan { steps, .. } = crate::Plan::parse(&format!(
        r#"[[step]]
name = "held"
hold_open = [{missing}]
action.run = {{ command = ["sh", "-c", "exit 0"] }}

[[step]]
name = "written"
action.run = {{ command = ["sh", "-c", "exit 0"], json = {{ "/a" = 1 }}, json_file = {written} }}

[[step]]
name = "unstarted"
action.run = {{ command = ["/ftlproxy-absent"] }}
"#,
        missing = quoted(&missing),
        written = quoted(&written),
    ))
    .unwrap();
    let records: Vec<(bool, Vec<String>)> = steps
        .iter()
        .map(|step| {
            let outcome = super::run(step, None, &mut Values::default());
            (outcome.ok, outcome.failures)
        })
        .collect();
    assert_eq!(
        records,
        [
            (
                false,
                vec![format!(
                    "{} does not open: No such file or directory (os error 2)",
                    missing.display()
                )]
            ),
            (
                false,
                vec![format!(
                    "{} exists before the command runs",
                    written.display()
                )]
            ),
            (
                false,
                vec![
                    "/ftlproxy-absent does not start: No such file or directory (os error 2)"
                        .to_owned()
                ]
            ),
        ]
    );
}

#[test]
fn a_caller_sized_ioctl_is_judged_by_how_it_ends_and_by_the_bytes_it_leaves() {
    let enotty = rustix::io::Errno::NOTTY.raw_os_error();
    let crate::Plan { steps, .. } = crate::Plan::parse(&format!(
        r#"drivers = ["d"]

[[step]]
name = "not a DRM node"
action.caller_sized_ioctl = {{ node = "/dev/null", nr = 0x9f, argument = [1, 2], errno = {enotty}, after = [1, 2] }}

[[step]]
name = "expected to succeed"
action.caller_sized_ioctl = {{ node = "/dev/null", nr = 0x9f, argument = [1, 2], after = [2, 1] }}

[[step]]
name = "absent"
action.caller_sized_ioctl = {{ node = "{ABSENT}", nr = 0x9f, argument = [], after = [] }}
"#
    ))
    .unwrap();
    let outcomes: Vec<Outcome> = (steps.iter())
        .map(|step| super::run(step, None, &mut Values::default()))
        .collect();
    let records: Vec<(bool, &[String])> = (outcomes.iter())
        .map(|outcome| (outcome.ok, outcome.failures.as_slice()))
        .collect();
    assert_eq!(
        records,
        [
            (true, &[][..]),
            (
                false,
                &[
                    format!(
                        "the ioctl 0xc002649f fails with errno {enotty}, and the plan expects \
                         that it succeeds"
                    ),
                    "the ioctl 0xc002649f leaves the argument bytes [1, 2], and the plan expects \
                     [2, 1]"
                        .to_owned(),
                ][..]
            ),
            (
                false,
                &[format!(
                    "{ABSENT} does not open: No such file or directory (os error 2)"
                )][..]
            ),
        ]
    );
    assert!(matches!(
        &outcomes[1].evidence,
        Evidence::CallerSizedIoctl { errno: Some(errno), after } if *errno == enotty && after == &[1, 2]
    ));
    assert!(matches!(outcomes[2].evidence, Evidence::None));
}

#[test]
fn the_source_of_a_step_failure_is_the_error_that_caused_it() {
    use std::error::Error;
    use std::io;

    let path = std::path::Path::new(ABSENT);
    let caused = [
        StepFailure::HoldOpen {
            path,
            error: missing(),
        },
        StepFailure::CommandStart {
            program: "ftlproxy-absent",
            error: missing(),
        },
        StepFailure::Check(CheckFailure::Document(check::DocumentError::Read {
            path: path.to_owned(),
            error: missing(),
        })),
        StepFailure::Check(CheckFailure::KernelLog(kmsg::KmsgError::Open(missing()))),
        StepFailure::Drm(drm::DrmFailure::Syncobj(drm::SyncobjError::Ioctl {
            ioctl: "DRM_IOCTL_SYNCOBJ_CREATE",
            error: missing(),
        })),
        StepFailure::Drm(drm::DrmFailure::Ioctls(drm::DrmIoctlsError::Kmsg(
            kmsg::KmsgError::Read(missing()),
        ))),
        StepFailure::Drm(drm::DrmFailure::NodeNotOpened(drm::NodeOpenError {
            node: path.to_owned(),
            error: missing(),
        })),
        StepFailure::Device(device::DeviceFailure::Functions(
            device::FunctionsError::ReadDevices(missing()),
        )),
    ];
    for failure in &caused {
        let cause = failure.source();
        assert_eq!(
            cause
                .and_then(<dyn Error>::downcast_ref::<io::Error>)
                .map(io::Error::kind),
            Some(io::ErrorKind::NotFound),
            "{failure:?}"
        );
        assert!(cause.and_then(Error::source).is_none(), "{failure:?}");
    }
    let uncaused = [
        StepFailure::EmptyCommand,
        StepFailure::Drm(drm::DrmFailure::IoctlNotLogged {
            ioctl: "DRM_IOCTL_VERSION".to_owned(),
        }),
        StepFailure::Drm(drm::DrmFailure::CallerSizedErrno {
            cmd: 0xc000_649f,
            errno: Some(22),
            expected: None,
        }),
        StepFailure::Drm(drm::DrmFailure::CallerSizedBytes {
            cmd: 0xc001_649f,
            after: vec![1],
            expected: vec![2],
        }),
        StepFailure::Device(device::DeviceFailure::NoTransportFunction),
        StepFailure::Check(CheckFailure::Status {
            status: None,
            expected: 0,
        }),
    ];
    for failure in &uncaused {
        assert!(failure.source().is_none(), "{failure:?}");
    }
}

const ABSENT: &str = "/ftlproxy-absent";

fn missing() -> std::io::Error {
    std::io::Error::from(std::io::ErrorKind::NotFound)
}

fn unparsed() -> serde_json::Error {
    serde_json::from_str::<serde_json::Value>("{").unwrap_err()
}

fn assert_texts<'r>(failures: impl IntoIterator<Item = (StepFailure<'r>, String)>) {
    for (failure, text) in failures {
        assert_eq!(texts([failure]), [text]);
    }
}

#[test]
fn the_text_of_a_failed_command_or_check_names_what_failed_and_then_its_cause() {
    let path = std::path::Path::new(ABSENT);
    let reason = missing().to_string();
    let json_reason = unparsed().to_string();
    let document = |error| StepFailure::Check(CheckFailure::Document(error));
    let kernel_log = |error| StepFailure::Check(CheckFailure::KernelLog(error));
    assert_texts([
        (
            StepFailure::HoldOpen {
                path,
                error: missing(),
            },
            format!("{ABSENT} does not open: {reason}"),
        ),
        (
            StepFailure::CommandStart {
                program: ABSENT,
                error: missing(),
            },
            format!("{ABSENT} does not start: {reason}"),
        ),
        (
            document(check::DocumentError::Read {
                path: path.to_owned(),
                error: missing(),
            }),
            format!("{ABSENT} cannot be read: {reason}"),
        ),
        (
            document(check::DocumentError::FileJson {
                path: path.to_owned(),
                error: unparsed(),
            }),
            format!("{ABSENT} is not JSON: {json_reason}"),
        ),
        (
            document(check::DocumentError::OutputJson(unparsed())),
            format!("the standard output is not JSON: {json_reason}"),
        ),
        (
            kernel_log(kmsg::KmsgError::Open(missing())),
            format!("/dev/kmsg does not open: {reason}"),
        ),
        (
            kernel_log(kmsg::KmsgError::Seek(missing())),
            format!("/dev/kmsg cannot be read from its end: {reason}"),
        ),
        (
            kernel_log(kmsg::KmsgError::Read(missing())),
            format!("/dev/kmsg cannot be read: {reason}"),
        ),
    ]);
}

#[test]
fn the_text_of_a_failed_drm_action_names_what_failed_and_then_its_cause() {
    let not_opened = || drm::NodeOpenError {
        node: std::path::PathBuf::from(ABSENT),
        error: missing(),
    };
    let reason = missing().to_string();
    let syncobj = |error| StepFailure::Drm(drm::DrmFailure::Syncobj(error));
    let ioctls = |error| StepFailure::Drm(drm::DrmFailure::Ioctls(error));
    assert_texts([
        (
            syncobj(drm::SyncobjError::Open(not_opened())),
            format!("{ABSENT} does not open: {reason}"),
        ),
        (
            syncobj(drm::SyncobjError::Ioctl {
                ioctl: "DRM_IOCTL_SYNCOBJ_CREATE",
                error: missing(),
            }),
            format!("DRM_IOCTL_SYNCOBJ_CREATE fails: {reason}"),
        ),
        (
            ioctls(drm::DrmIoctlsError::Open(not_opened())),
            format!("{ABSENT} does not open: {reason}"),
        ),
        (
            StepFailure::Drm(drm::DrmFailure::NodeNotOpened(not_opened())),
            format!("{ABSENT} does not open: {reason}"),
        ),
        (
            ioctls(drm::DrmIoctlsError::Kmsg(kmsg::KmsgError::Read(missing()))),
            format!("/dev/kmsg cannot be read: {reason}"),
        ),
        (
            ioctls(drm::DrmIoctlsError::ReadDebug(missing())),
            format!("/sys/module/drm/parameters/debug cannot be read: {reason}"),
        ),
        (
            ioctls(drm::DrmIoctlsError::WriteDebug(missing())),
            format!("/sys/module/drm/parameters/debug cannot be written: {reason}"),
        ),
    ]);
}

#[test]
fn the_text_of_a_caller_sized_ioctl_that_ends_otherwise_has_how_it_ended_and_the_expected_end() {
    let errno = |errno, expected| {
        StepFailure::Drm(drm::DrmFailure::CallerSizedErrno {
            cmd: 0xc006_649f,
            errno,
            expected,
        })
    };
    assert_texts([
        (
            errno(Some(22), None),
            "the ioctl 0xc006649f fails with errno 22, and the plan expects that it succeeds"
                .to_owned(),
        ),
        (
            errno(None, Some(5)),
            "the ioctl 0xc006649f succeeds, and the plan expects that it fails with errno 5"
                .to_owned(),
        ),
        (
            StepFailure::Drm(drm::DrmFailure::CallerSizedBytes {
                cmd: 0xc003_649f,
                after: vec![1, 3, 2],
                expected: vec![1, 2, 3],
            }),
            "the ioctl 0xc003649f leaves the argument bytes [1, 3, 2], and the plan expects \
             [1, 2, 3]"
                .to_owned(),
        ),
    ]);
}

#[test]
fn the_text_of_a_failed_search_for_pci_functions_names_what_failed_and_then_its_cause() {
    let reason = missing().to_string();
    let functions = |error| StepFailure::Device(device::DeviceFailure::Functions(error));
    assert_texts([
        (
            functions(device::FunctionsError::ReadDevices(missing())),
            format!("/sys/bus/pci/devices cannot be read: {reason}"),
        ),
        (
            functions(device::FunctionsError::ReadDriver(missing())),
            format!("/sys/bus/pci/drivers/ftlproxy cannot be read: {reason}"),
        ),
        (
            functions(device::FunctionsError::Events(missing())),
            format!("the events of the kernel cannot be read: {reason}"),
        ),
    ]);
}
