// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod c_functions;
mod lint_clean;

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fmt, fs, io};

use ftlproxy_causes::causes;

use c_functions::with_c_functions;
use lint_clean::satisfy_lints;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", causes(&error));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), RewriteError> {
    let mut arguments = env::args_os().skip(1);
    let (Some(path), None) = (arguments.next(), arguments.next()) else {
        return Err(RewriteError::Usage);
    };
    let path = PathBuf::from(path);
    let code = match fs::read_to_string(&path) {
        Ok(code) => code,
        Err(source) => return Err(RewriteError::Read { path, source }),
    };
    let mut file = match syn::parse_file(&code) {
        Ok(file) => file,
        Err(source) => return Err(RewriteError::Parse { path, source }),
    };
    satisfy_lints(&mut file);
    with_c_functions(&mut file);
    fs::write(&path, prettyplease::unparse(&file))
        .map_err(|source| RewriteError::Write { path, source })
}

#[derive(Debug)]
enum RewriteError {
    Usage,
    Read { path: PathBuf, source: io::Error },
    Parse { path: PathBuf, source: syn::Error },
    Write { path: PathBuf, source: io::Error },
}

impl fmt::Display for RewriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(f, "usage: ftlproxy-sys-lint-clean <bindings>"),
            Self::Read { path, .. } => write!(f, "cannot read {}", path.display()),
            Self::Parse { path, .. } => {
                write!(
                    f,
                    "cannot parse the Rust that bindgen wrote to {}",
                    path.display()
                )
            }
            Self::Write { path, .. } => write!(f, "cannot write {}", path.display()),
        }
    }
}

impl Error for RewriteError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Usage => None,
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
        }
    }
}
