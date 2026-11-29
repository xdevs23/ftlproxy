// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

use serde::Serialize;

use crate::error::{Error, as_text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Program {
    Ffmpeg,
    Ffprobe,
    Mpv,
}

pub(crate) struct Ran {
    pub stdout: Vec<u8>,
    pub status: ExitStatus,
    pub seconds: f64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RunError {
    CreateLog {
        log: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    Start {
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    Exited {
        #[serde(serialize_with = "as_text")]
        status: ExitStatus,
        log: PathBuf,
    },
}

impl Program {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Program::Ffmpeg => "ffmpeg",
            Program::Ffprobe => "ffprobe",
            Program::Mpv => "mpv",
        }
    }

    pub(crate) fn run_to_end<I: AsRef<OsStr>>(
        self,
        args: impl IntoIterator<Item = I>,
        env: &[(&str, &str)],
        log: &Path,
    ) -> Result<Ran, Error> {
        let stderr = File::create(log).map_err(|source| {
            self.failed(RunError::CreateLog {
                log: log.to_owned(),
                source,
            })
        })?;
        let started = Instant::now();
        let output = Command::new(self.name())
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stderr(stderr)
            .output()
            .map_err(|source| self.failed(RunError::Start { source }))?;
        Ok(Ran {
            stdout: output.stdout,
            status: output.status,
            seconds: started.elapsed().as_secs_f64(),
        })
    }

    pub(crate) fn run<I: AsRef<OsStr>>(
        self,
        args: impl IntoIterator<Item = I>,
        log: &Path,
    ) -> Result<Ran, Error> {
        let ran = self.run_to_end(args, &[], log)?;
        if ran.status.success() {
            Ok(ran)
        } else {
            Err(self.failed(RunError::Exited {
                status: ran.status,
                log: log.to_owned(),
            }))
        }
    }

    fn failed(self, cause: RunError) -> Error {
        Error::RunProgram {
            program: self,
            cause,
        }
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::CreateLog { log, source } => {
                write!(f, "creating {} failed: {source}", log.display())
            }
            RunError::Start { source } => write!(f, "it did not start: {source}"),
            RunError::Exited { status, log } => {
                write!(f, "it exited with {status}, see {}", log.display())
            }
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RunError::CreateLog { source, .. } | RunError::Start { source } => Some(source),
            RunError::Exited { .. } => None,
        }
    }
}
