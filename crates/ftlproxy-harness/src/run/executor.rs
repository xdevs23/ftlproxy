// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use ftlproxy_exec::Source;
use ftlproxy_executor::io_error;
use ftlproxy_plan::{Identity, Requirement};
use ftlproxy_vendors_host::Vendor;

use super::{CollectError, write_run_file};

pub(super) fn describe(executor: &Source) -> Result<(Identity, Vec<Requirement>), CollectError> {
    let opened = executor
        .open(Vendor::from_drm_name, None)
        .map_err(|source| CollectError::ExecutorUnopenable {
            executor: executor.clone(),
            source,
        })?
        .executor;
    let device = opened
        .identity()
        .map_err(|errno| CollectError::IdentityUnread {
            executor: executor.clone(),
            source: io_error(errno),
        })?;
    let satisfied = [
        opened.replies().then_some(Requirement::Replies),
        opened.runs_work().then_some(Requirement::Work),
    ];
    Ok((
        Identity::of(&device),
        satisfied.into_iter().flatten().collect(),
    ))
}

pub(super) fn reference_queries(
    probe: &Path,
    executor: &Source,
    out: &Path,
) -> Result<(), CollectError> {
    let output = Command::new(probe)
        .args(["queries", "--executor", &executor.to_string()])
        .stderr(Stdio::inherit())
        .process_group(0)
        .output()
        .map_err(CollectError::ProbeUnstartable)?;
    if !output.status.success() {
        return Err(CollectError::ProbeFailed {
            executor: executor.clone(),
            status: output.status,
        });
    }
    write_run_file(out, &output.stdout)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn the_probe_runs_in_a_process_group_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("probe");
        let script = "#!/bin/sh\nread -r pid _ _ _ group _ < /proc/$$/stat\n\
                      [ \"$pid\" = \"$group\" ] && echo leader || echo member\n";
        fs::write(&probe, script).unwrap();
        fs::set_permissions(&probe, Permissions::from_mode(0o755)).unwrap();
        let out = dir.path().join("queries");
        let executor: Source = "emulated:synthetic.json".parse().unwrap();
        reference_queries(&probe, &executor, &out).unwrap();
        assert_eq!(fs::read_to_string(&out).unwrap(), "leader\n");
    }
}
