// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod compare;
mod decode;
mod error;

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ftlproxy_exec::Source;
use ftlproxy_exec_snapshot::{Origin, Snapshot};
use ftlproxy_host_driver::HostDriver;
use ftlproxy_report::print_failure;
use ftlproxy_vendors_host::Vendor;
use time::OffsetDateTime;

use crate::error::ProbeUnfinished;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Prints the identity of the device and the report of its vendor on the calls of a snapshot
    /// as JSON.
    Queries {
        /// The executor: node:<render node>, vsock:<cid>:<port>, tcp:<host or ip>:<port>,
        /// unix:<path> or snapshot:<file>.
        #[arg(long)]
        executor: Source,
    },
    /// Writes a snapshot of the device to a file.
    Capture {
        /// The executor: node:<render node>, vsock:<cid>:<port>, tcp:<host or ip>:<port>,
        /// unix:<path> or snapshot:<file>.
        #[arg(long)]
        executor: Source,
        /// The snapshot file.
        #[arg(long)]
        out: PathBuf,
    },
    /// Prints where two outputs of `queries` differ, as JSON pointers with both values, the
    /// allowed differences apart from the others. Exits with 1 if they differ other than
    /// allowed.
    Compare {
        /// The first output.
        left: PathBuf,
        /// The second output.
        right: PathBuf,
        /// A regular expression that matches the whole of each pointer where the outputs may
        /// differ, such as a reading of a clock.
        #[arg(long)]
        allow: Vec<compare::PointerPattern>,
        /// Allows the differences at the fields that the guest rewrites, after the guest
        /// rewrite registry.
        #[arg(long)]
        allow_guest_rewrites: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            print_failure("ftlproxy-probe", &error);
            ExitCode::from(2)
        }
    }
}

fn run(command: Command) -> Result<bool, ProbeUnfinished> {
    match command {
        Command::Queries { executor } => {
            let captured = capture(&executor)?;
            let decoded = decode::snapshot(&captured.snapshot, captured.vendor)
                .and_then(|decoded| decoded.to_json())
                .map_err(ProbeUnfinished::QueriesUnwritten)?;
            println!("{decoded}");
            Ok(true)
        }
        Command::Capture { executor, out } => {
            (capture(&executor)?.snapshot.write(&out))
                .map_err(|source| ProbeUnfinished::SnapshotUnwritten { file: out, source })?;
            Ok(true)
        }
        Command::Compare {
            left,
            right,
            allow,
            allow_guest_rewrites,
        } => {
            let read = |path: &PathBuf| -> Result<serde_json::Value, ProbeUnfinished> {
                let text = fs::read(path).map_err(|source| ProbeUnfinished::OutputUnreadable {
                    file: path.clone(),
                    source,
                })?;
                serde_json::from_slice(&text).map_err(|source| ProbeUnfinished::OutputNotJson {
                    file: path.clone(),
                    source,
                })
            };
            let documents = [read(&left)?, read(&right)?];
            let mut rewritten = std::collections::BTreeSet::new();
            if allow_guest_rewrites {
                for (path, document) in [&left, &right].into_iter().zip(&documents) {
                    rewritten.extend(compare::guest_rewrites(document).map_err(|source| {
                        ProbeUnfinished::GuestRewritesUnknown {
                            file: path.clone(),
                            source,
                        }
                    })?);
                }
            }
            let [left, right] = documents;
            let comparison =
                compare::split_allowed(compare::differences(&left, &right), |pointer| {
                    rewritten.contains(pointer)
                        || allow.iter().any(|pattern| pattern.matches(pointer))
                });
            println!("{}", comparison.to_json());
            Ok(comparison.differing.is_empty())
        }
    }
}

struct Captured {
    snapshot: Snapshot,
    vendor: Vendor,
}

fn capture(executor: &Source) -> Result<Captured, ProbeUnfinished> {
    let opened = executor
        .open(Vendor::from_drm_name, None)
        .map_err(ProbeUnfinished::ExecutorUnopened)?;
    let origin = Origin::Captured {
        executor: executor.to_string(),
        at: OffsetDateTime::now_utc(),
    };
    let vendor = opened.vendor;
    let snapshot = Snapshot::capture(&*opened.executor, origin, |call| {
        vendor.sweep(call);
    })
    .map_err(|source| ProbeUnfinished::SnapshotUncaptured {
        executor: executor.clone(),
        source,
    })?;
    Ok(Captured { snapshot, vendor })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::GuestRewritesError;
    use crate::decode::tests::snapshot_of;
    use ftlproxy_xe::DRIVER_NAME;

    fn compare_failure(
        left: PathBuf,
        right: PathBuf,
        allow_guest_rewrites: bool,
    ) -> ProbeUnfinished {
        let command = Command::Compare {
            left,
            right,
            allow: Vec::new(),
            allow_guest_rewrites,
        };
        run(command).unwrap_err()
    }

    #[test]
    fn a_missing_output_is_named_as_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        let error = compare_failure(missing.clone(), missing.clone(), false);
        assert!(
            matches!(&error, ProbeUnfinished::OutputUnreadable { file, .. } if *file == missing),
            "{error:?}"
        );
    }

    #[test]
    fn an_output_that_is_not_json_is_named_by_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("text.json");
        fs::write(&text, "not json").unwrap();
        let error = compare_failure(text.clone(), text.clone(), false);
        assert!(
            matches!(&error, ProbeUnfinished::OutputNotJson { file, .. } if *file == text),
            "{error:?}"
        );
    }

    #[test]
    fn a_document_that_is_not_an_output_of_queries_has_unknown_guest_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.json");
        fs::write(&empty, "{}").unwrap();
        let error = compare_failure(empty.clone(), empty.clone(), true);
        assert!(
            matches!(
                &error,
                ProbeUnfinished::GuestRewritesUnknown { file, source: GuestRewritesError::NotQueriesOutput(_) }
                    if *file == empty
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_missing_snapshot_does_not_open_as_an_executor() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        let error = capture(&Source::Snapshot(missing)).err().unwrap();
        assert!(
            matches!(error, ProbeUnfinished::ExecutorUnopened(_)),
            "{error:?}"
        );
    }

    #[test]
    fn a_snapshot_that_cannot_be_written_is_named_by_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device.json");
        snapshot_of(DRIVER_NAME, Vec::new()).write(&device).unwrap();
        let out = dir.path().join("missing").join("out.json");
        let error = run(Command::Capture {
            executor: Source::Snapshot(device),
            out: out.clone(),
        })
        .unwrap_err();
        assert!(
            matches!(&error, ProbeUnfinished::SnapshotUnwritten { file, .. } if *file == out),
            "{error:?}"
        );
    }

    #[test]
    fn a_snapshot_of_a_served_driver_is_captured_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device.json");
        snapshot_of(DRIVER_NAME, Vec::new()).write(&device).unwrap();
        let out = dir.path().join("out.json");
        let captured = run(Command::Capture {
            executor: Source::Snapshot(device),
            out: out.clone(),
        });
        assert!(matches!(captured, Ok(true)), "{captured:?}");
        assert!(out.is_file());
    }
}
