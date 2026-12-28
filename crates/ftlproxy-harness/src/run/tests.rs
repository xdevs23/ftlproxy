// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;

use clap::error::ErrorKind;
use ftlproxy_causes::causes;
use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_wire::PciConfigHeader;
use nix::sys::signal::{Signal, raise};

use super::fixtures::{run, tools_never_started};
use super::*;
use crate::guests::MissingFromManifest;
use crate::interrupts::Interrupt;

#[test]
fn the_command_line_takes_a_relay_socket_without_a_host_log_and_with_a_path_qemu_can_carry() {
    #[derive(clap::Parser)]
    struct RunCommand {
        #[command(flatten)]
        run: Run,
    }
    let parse = |extra: &str| {
        let arguments = format!(
            "run --kernel k7_2 --closure base --memory 2048 --cpus 4 \
             --module m.ko --plan p.toml --evidence e --executor snapshot:s.json {extra}"
        );
        <RunCommand as clap::Parser>::try_parse_from(arguments.split_whitespace())
            .map(|command| command.run.relay_socket)
    };
    let socket = "--relay-socket /run/r.sock";
    assert!(parse(socket).unwrap().is_some());
    let refusal = |extra: &str| parse(extra).unwrap_err().kind();
    assert_eq!(
        refusal(&format!("{socket} --host-log l")),
        ErrorKind::ArgumentConflict
    );
    assert_eq!(
        refusal("--relay-socket /run/\"r\".sock"),
        ErrorKind::ValueValidation
    );
}

#[test]
fn a_run_that_did_not_collect_its_evidence_names_the_next_step_of_its_cause() {
    let missing = MissingFromManifest::Kernel("k0".into());
    let next_step = missing.next_step();
    let failed = RunError::Uncollected(Uncollected {
        dir: None,
        error: Box::new(CollectError::NotInManifest(missing)),
    });
    assert_eq!(failed.next_step(), next_step);
}

#[test]
fn only_a_run_with_an_executor_reads_a_host_log() {
    let logs = tempfile::tempdir().unwrap();
    let existing = fs::canonicalize(logs.path()).unwrap();
    let missing = logs.path().join("missing");
    let vsock = Some("vsock:2:22598");
    let node = Some("node:/dev/dri/renderD128");
    for (executor, host_log, found) in [
        (
            vsock,
            Some(existing.as_path()),
            Some(Some(existing.clone())),
        ),
        (node, Some(existing.as_path()), Some(Some(existing.clone()))),
        (vsock, Some(missing.as_path()), None),
        (None, Some(existing.as_path()), None),
        (vsock, None, Some(None)),
        (node, None, Some(None)),
        (None, None, Some(None)),
    ] {
        let host_log_dir = run(executor, host_log).host_log_dir();
        assert_eq!(host_log_dir.ok(), found, "{executor:?}, {host_log:?}");
    }
}

fn snapshot_of_driver(driver: &str) -> Snapshot {
    Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "a device of the driver".into(),
        },
        identity: SnapshotIdentity {
            pci_config: PciConfigHeader([0; _]),
            drm: SnapshotDrm {
                major: 1,
                minor: 0,
                patch: 0,
                name: driver.into(),
                date: "0".into(),
                desc: String::new(),
            },
            character_minors: Vec::new(),
        },
        calls: Vec::new(),
        character_calls: BTreeMap::new(),
    }
}

#[test]
fn a_run_refuses_a_plan_that_lists_a_driver_that_no_vendor_serves_before_it_boots() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = dir.path().join("snapshot.json");
    snapshot_of_driver("xe").write(&snapshot).unwrap();
    let mut run = run(Some(&format!("snapshot:{}", snapshot.display())), None);
    let module = dir.path().join("module.ko");
    run.plan = dir.path().join("plan.toml");
    run.evidence = dir.path().join("evidence");
    fs::write(&module, "module").unwrap();
    run.module = Some(module);
    let plan =
        "drivers = [\"xe\", \"xee\"]\n[[step]]\nname = \"s\"\naction = \"transport_device\"\n";
    fs::write(&run.plan, plan).unwrap();
    let tools = tools_never_started(dir.path());
    let blocked = while_blocked(|interrupts| run.collect(&tools, dir.path(), interrupts));
    let refused = blocked.unwrap().work.unwrap_err();
    assert_eq!(refused.dir, None);
    assert!(!run.evidence.exists());
    let CollectError::PlanDriverUnserved { plan, source } = &*refused.error else {
        panic!("the run refuses its plan: {:?}", refused.error);
    };
    assert_eq!(*plan, run.plan);
    assert_eq!(source.drm_name, b"xee");
    assert!(causes(&refused.error).starts_with(&format!("{}: ", run.plan.display())));
}

fn run_of_a_syncobj_plan(dir: &Path) -> Run {
    let mut run = run(None, None);
    let module = dir.join("module.ko");
    run.plan = dir.join("plan.toml");
    run.evidence = dir.join("evidence");
    fs::write(&module, "module").unwrap();
    run.module = Some(module);
    fs::write(
        &run.plan,
        "[[step]]\nname = \"s\"\naction.syncobj = \"/dev/null\"\n",
    )
    .unwrap();
    run
}

#[test]
fn a_run_that_starts_after_an_interrupt_creates_no_run_directory_and_boots_no_guest() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_of_a_syncobj_plan(dir.path());
    let tools = tools_never_started(dir.path());
    let blocked = while_blocked(|interrupts| {
        raise(Signal::SIGINT).unwrap();
        run.collect(&tools, dir.path(), interrupts)
    })
    .unwrap();
    assert_eq!(blocked.interrupt, Some(Interrupt));
    let not_booted = CollectOutcome::NotBootedAfterInterrupt { dir: None };
    assert_eq!(blocked.work.unwrap(), not_booted);
    assert!(!run.evidence.exists());
}

#[test]
fn a_run_interrupted_before_qemu_would_start_boots_no_guest_and_names_its_run_directory() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_of_a_syncobj_plan(dir.path());
    let tools = tools_never_started(dir.path());
    let blocked = while_blocked(|interrupts| {
        let prepared = run.prepare(&tools).unwrap();
        let run_dir = run.create_run_dir().unwrap();
        raise(Signal::SIGINT).unwrap();
        let qemu = &tools.guests.qemu;
        let collected = run.collect_into(RunDir(&run_dir), qemu, prepared, dir.path(), interrupts);
        (run_dir, collected)
    })
    .unwrap();
    assert_eq!(blocked.interrupt, Some(Interrupt));
    let (run_dir, collected) = blocked.work;
    assert!(RunDir(&run_dir).inputs().is_file());
    let not_booted = CollectOutcome::NotBootedAfterInterrupt { dir: Some(run_dir) };
    assert_eq!(collected.unwrap(), not_booted);
}

fn write_program(program: &Path, script: &str) {
    fs::write(program, script).unwrap();
    fs::set_permissions(program, Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_run_interrupted_while_its_relay_starts_boots_no_guest_and_names_its_run_directory() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = dir.path().join("snapshot.json");
    snapshot_of_driver("xe").write(&snapshot).unwrap();
    let mut run = run_of_a_syncobj_plan(dir.path());
    run.setup.executor = Some(format!("snapshot:{}", snapshot.display()).parse().unwrap());
    let plan = "drivers = [\"xe\"]\n[[step]]\nname = \"s\"\naction = \"transport_device\"\n";
    fs::write(&run.plan, plan).unwrap();
    let tools = tools_never_started(dir.path());
    write_program(tools.probe.as_deref().unwrap(), "#!/bin/sh\necho queries\n");
    let relay = &tools.test_relay.as_ref().unwrap().program;
    write_program(relay, "#!/bin/sh\nexec tail -f /dev/null\n");
    let blocked = while_blocked(|interrupts| {
        let prepared = run.prepare(&tools).unwrap();
        let run_dir = run.create_run_dir().unwrap();
        raise(Signal::SIGINT).unwrap();
        let qemu = &tools.guests.qemu;
        let collected = run.collect_into(RunDir(&run_dir), qemu, prepared, dir.path(), interrupts);
        (run_dir, collected)
    })
    .unwrap();
    assert_eq!(blocked.interrupt, Some(Interrupt));
    let (run_dir, collected) = blocked.work;
    assert!(RunDir(&run_dir).relay_output().is_file());
    let not_booted = CollectOutcome::NotBootedAfterInterrupt { dir: Some(run_dir) };
    assert_eq!(collected.unwrap(), not_booted);
}
