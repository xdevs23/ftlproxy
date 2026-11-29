// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ftlproxy_causes::failure_line;

pub use ftlproxy_causes::NextStep;

pub struct OutDir {
    path: PathBuf,
}

impl OutDir {
    /// # Errors
    ///
    /// When `OUT_DIR` is not set, so the program does not run as a build script of cargo.
    pub fn of_build_script() -> Result<Self, OutFileUnwritten> {
        env::var_os("OUT_DIR")
            .map(|path| OutDir { path: path.into() })
            .ok_or(OutFileUnwritten::OutDirUnset)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn write(
        &self,
        name: impl AsRef<Path>,
        contents: impl AsRef<[u8]>,
    ) -> Result<PathBuf, OutFileUnwritten> {
        let path = self.path.join(name);
        match fs::write(&path, contents) {
            Ok(()) => Ok(path),
            Err(source) => Err(OutFileUnwritten::Write { path, source }),
        }
    }
}

#[derive(Debug)]
pub enum OutFileUnwritten {
    OutDirUnset,
    Write { path: PathBuf, source: io::Error },
}

impl fmt::Display for OutFileUnwritten {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OutFileUnwritten::OutDirUnset => {
                f.write_str("OUT_DIR is not set, so the build script ran outside cargo")
            }
            OutFileUnwritten::Write { path, .. } => write!(f, "cannot write {}", path.display()),
        }
    }
}

impl Error for OutFileUnwritten {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            OutFileUnwritten::OutDirUnset => None,
            OutFileUnwritten::Write { source, .. } => Some(source),
        }
    }
}

impl NextStep for OutFileUnwritten {
    fn next_step(&self) -> &'static str {
        match self {
            OutFileUnwritten::OutDirUnset => "build the crate with cargo",
            OutFileUnwritten::Write { .. } => "check that the cargo target directory is writable",
        }
    }
}

#[must_use]
pub fn finish_build_script(result: Result<(), impl Error + NextStep>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", failure_line(&error));
            ExitCode::FAILURE
        }
    }
}
