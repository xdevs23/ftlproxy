// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use ftlproxy_exec::{OpenError, Source};
use ftlproxy_report::NextStep;

use crate::compare::GuestRewritesError;

#[derive(Debug)]
pub(crate) enum ProbeUnfinished {
    ExecutorUnopened(OpenError),
    SnapshotUncaptured {
        executor: Source,
        source: io::Error,
    },
    QueriesUnwritten(serde_json::Error),
    SnapshotUnwritten {
        file: PathBuf,
        source: io::Error,
    },
    OutputUnreadable {
        file: PathBuf,
        source: io::Error,
    },
    OutputNotJson {
        file: PathBuf,
        source: serde_json::Error,
    },
    GuestRewritesUnknown {
        file: PathBuf,
        source: GuestRewritesError,
    },
}

impl fmt::Display for ProbeUnfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeUnfinished::ExecutorUnopened(_) => f.write_str("cannot open the executor"),
            ProbeUnfinished::SnapshotUncaptured { executor, .. } => {
                write!(f, "cannot capture a snapshot of the device of {executor}")
            }
            ProbeUnfinished::QueriesUnwritten(_) => {
                f.write_str("cannot write the answers of the device as JSON")
            }
            ProbeUnfinished::SnapshotUnwritten { file, .. } => {
                write!(f, "cannot write the snapshot {}", file.display())
            }
            ProbeUnfinished::OutputUnreadable { file, .. } => {
                write!(f, "cannot read the output {}", file.display())
            }
            ProbeUnfinished::OutputNotJson { file, .. } => {
                write!(f, "the output {} is not JSON", file.display())
            }
            ProbeUnfinished::GuestRewritesUnknown { file, .. } => write!(
                f,
                "cannot tell the fields that a guest rewrites in {}",
                file.display()
            ),
        }
    }
}

impl Error for ProbeUnfinished {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ProbeUnfinished::ExecutorUnopened(source) => Some(source),
            ProbeUnfinished::SnapshotUncaptured { source, .. }
            | ProbeUnfinished::SnapshotUnwritten { source, .. }
            | ProbeUnfinished::OutputUnreadable { source, .. } => Some(source),
            ProbeUnfinished::QueriesUnwritten(source)
            | ProbeUnfinished::OutputNotJson { source, .. } => Some(source),
            ProbeUnfinished::GuestRewritesUnknown { source, .. } => Some(source),
        }
    }
}

impl NextStep for ProbeUnfinished {
    fn next_step(&self) -> &'static str {
        match self {
            ProbeUnfinished::ExecutorUnopened(open) => open.next_step(),
            ProbeUnfinished::SnapshotUncaptured { .. } => {
                "check that the device behind --executor gives its identity and opens a session"
            }
            ProbeUnfinished::QueriesUnwritten(_) => {
                "report a fault of ftlproxy-probe: the report of the vendor of the device does not serialize"
            }
            ProbeUnfinished::SnapshotUnwritten { .. } => {
                "check that the directory of --out exists and is writable"
            }
            ProbeUnfinished::OutputUnreadable { .. } => {
                "check that the file exists and that this user may read it"
            }
            ProbeUnfinished::OutputNotJson { .. } => "pass files that queries printed",
            ProbeUnfinished::GuestRewritesUnknown { .. } => {
                "pass outputs of queries for a device whose DRM driver a vendor supports, or leave out --allow-guest-rewrites"
            }
        }
    }
}
