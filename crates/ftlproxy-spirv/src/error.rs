// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use ftlproxy_out_dir::{NextStep, OutFileUnwritten};

#[derive(Debug)]
pub enum SpirvError {
    CompilerUnset {
        variable: &'static str,
    },
    ReadDirectory {
        path: PathBuf,
        source: io::Error,
    },
    OutFile(OutFileUnwritten),
    StartCompiler {
        variable: &'static str,
        compiler: PathBuf,
        source: io::Error,
    },
    CompileFailed {
        compiler: PathBuf,
        file: PathBuf,
        code: i32,
    },
    CompilerStopped {
        compiler: PathBuf,
        file: PathBuf,
        status: ExitStatus,
    },
}

impl fmt::Display for SpirvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpirvError::CompilerUnset { variable } => write!(f, "{variable} is not set"),
            SpirvError::ReadDirectory { path, .. } => {
                write!(f, "cannot read the directory {}", path.display())
            }
            SpirvError::OutFile(error) => error.fmt(f),
            SpirvError::StartCompiler {
                variable, compiler, ..
            } => write!(
                f,
                "cannot start {}, the compiler in {variable}",
                compiler.display()
            ),
            SpirvError::CompileFailed {
                compiler,
                file,
                code,
            } => write!(
                f,
                "{} failed on {} with exit code {code}",
                compiler.display(),
                file.display()
            ),
            SpirvError::CompilerStopped {
                compiler,
                file,
                status,
            } => write!(
                f,
                "{} stopped on {} with {status}",
                compiler.display(),
                file.display()
            ),
        }
    }
}

impl Error for SpirvError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SpirvError::CompilerUnset { .. }
            | SpirvError::CompileFailed { .. }
            | SpirvError::CompilerStopped { .. } => None,
            SpirvError::OutFile(error) => error.source(),
            SpirvError::ReadDirectory { source, .. } | SpirvError::StartCompiler { source, .. } => {
                Some(source)
            }
        }
    }
}

impl NextStep for SpirvError {
    fn next_step(&self) -> &'static str {
        match self {
            SpirvError::CompilerUnset { .. } => {
                "build in the development shell or with Nix, which set the variable"
            }
            SpirvError::ReadDirectory { .. } => {
                "check that the crate has the directory and that it can be read"
            }
            SpirvError::OutFile(error) => error.next_step(),
            SpirvError::StartCompiler { .. } => {
                "check that the variable gives a program that exists and can be run, as the \
                 development shell and the Nix build set it"
            }
            SpirvError::CompileFailed { .. } => {
                "correct the file as the messages of the compiler above show, then build again"
            }
            SpirvError::CompilerStopped { .. } => {
                "build again, and report the failure if the compiler stops again"
            }
        }
    }
}

impl From<OutFileUnwritten> for SpirvError {
    fn from(error: OutFileUnwritten) -> Self {
        SpirvError::OutFile(error)
    }
}
