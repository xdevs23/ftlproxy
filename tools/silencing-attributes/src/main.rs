// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod attributes;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fmt, fs, io};

use proc_macro2::{LexError, TokenStream};

use attributes::{SilencingAttribute, find_silencing_attributes};

fn main() -> ExitCode {
    let directories: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    if directories.is_empty() {
        eprintln!("usage: ftlproxy-silencing-attributes <directory>...");
        return ExitCode::from(2);
    }
    let found = match find_in_rust_files(&directories) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    for (path, attribute) in &found {
        println!(
            "{}:{}: {}",
            path.display(),
            attribute.line,
            attribute.silenced
        );
    }
    if found.is_empty() {
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "Each attribute above silences a lint or the formatter. Fix the code that the lint \
             reports, or write the code in a form that the formatter keeps, and remove the \
             attribute."
        );
        ExitCode::FAILURE
    }
}

fn find_in_rust_files(
    directories: &[PathBuf],
) -> Result<Vec<(PathBuf, SilencingAttribute)>, ReadError> {
    let mut files = Vec::new();
    for directory in directories {
        collect_rust_files(directory, &mut files)?;
    }
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).map_err(|source| ReadError::Read {
            path: path.clone(),
            source,
        })?;
        let tokens: TokenStream = text.parse().map_err(|source| ReadError::Lex {
            path: path.clone(),
            source,
        })?;
        found.extend(
            find_silencing_attributes(tokens)
                .into_iter()
                .map(|attribute| (path.clone(), attribute)),
        );
    }
    Ok(found)
}

fn collect_rust_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), ReadError> {
    let read_error = |source| ReadError::Read {
        path: directory.to_owned(),
        source,
    };
    for entry in fs::read_dir(directory).map_err(read_error)? {
        let path = entry.map_err(read_error)?.path();
        if path.is_dir() {
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[derive(Debug)]
enum ReadError {
    Read { path: PathBuf, source: io::Error },
    Lex { path: PathBuf, source: LexError },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Lex { path, source } => {
                write!(f, "{} is not Rust code: {source}", path.display())
            }
        }
    }
}

impl Error for ReadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Lex { source, .. } => Some(source),
        }
    }
}
