// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::Captured;
use super::failure::{CheckFailure, Expected, ShownIn};
use crate::{Field, Identity, IdentityField, Pattern, Run};

#[derive(Clone, Copy, Debug)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Stream::Stdout => "standard output",
            Stream::Stderr => "standard error",
        })
    }
}

#[must_use]
pub fn check_output<'r>(
    run: &'r Run,
    identity: Option<&'r Identity>,
    captured: &Captured,
) -> Vec<CheckFailure<'r>> {
    let mut failures = Vec::new();
    if captured.status != Some(run.status) {
        failures.push(CheckFailure::Status {
            status: captured.status,
            expected: run.status,
        });
    }
    let streams = [
        (Stream::Stdout, &run.stdout, &captured.stdout),
        (Stream::Stderr, &run.stderr, &captured.stderr),
    ];
    for (stream, patterns, text) in streams {
        failures.extend(check_patterns(stream, patterns, text, identity));
    }
    if !run.json.is_empty()
        || !run.json_matches.is_empty()
        || !run.identity.is_empty()
        || !run.json_files.is_empty()
    {
        match json_document(run, captured) {
            Ok(document) => {
                failures.extend(check_pointers(run, identity, &document));
                failures.extend(check_files(run, &document));
            }
            Err(failure) => failures.push(CheckFailure::Document(failure)),
        }
    }
    failures
}

fn json_document(run: &Run, captured: &Captured) -> Result<serde_json::Value, DocumentError> {
    match &run.json_file {
        Some(path) => {
            let failed = |error| DocumentError::Read {
                path: path.clone(),
                error,
            };
            let text = fs::read_to_string(path).map_err(failed)?;
            serde_json::from_str(&text).map_err(|error| DocumentError::FileJson {
                path: path.clone(),
                error,
            })
        }
        None => serde_json::from_str(&captured.stdout).map_err(DocumentError::OutputJson),
    }
}

#[derive(Debug)]
pub enum DocumentError {
    Read {
        path: PathBuf,
        error: io::Error,
    },
    FileJson {
        path: PathBuf,
        error: serde_json::Error,
    },
    OutputJson(serde_json::Error),
}

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DocumentError::Read { path, .. } => write!(f, "{} cannot be read", path.display()),
            DocumentError::FileJson { path, .. } => write!(f, "{} is not JSON", path.display()),
            DocumentError::OutputJson(_) => write!(f, "the {} is not JSON", Stream::Stdout),
        }
    }
}

impl Error for DocumentError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DocumentError::Read { error, .. } => Some(error),
            DocumentError::FileJson { error, .. } | DocumentError::OutputJson(error) => Some(error),
        }
    }
}

pub(super) fn check_fields<'r>(
    shown_in: ShownIn<'r>,
    fields: Vec<(IdentityField, &str)>,
    identity: Option<&'r Identity>,
) -> Vec<CheckFailure<'r>> {
    let mut failures = Vec::new();
    for (field, shown) in fields {
        match expected(identity, field) {
            Ok(expected) if expected.shown_as(shown) => {}
            Ok(expected) => failures.push(CheckFailure::Shown {
                shown_in,
                field,
                shown: shown.to_owned(),
                expected,
            }),
            Err(failure) => failures.push(failure),
        }
    }
    failures
}

fn check_patterns<'r>(
    stream: Stream,
    patterns: &'r [Pattern],
    text: &str,
    identity: Option<&'r Identity>,
) -> Vec<CheckFailure<'r>> {
    let mut failures = Vec::new();
    for pattern in patterns {
        match pattern.find(text) {
            Some(fields) => {
                failures.extend(check_fields(ShownIn::Stream(stream), fields, identity));
            }
            None => failures.push(CheckFailure::NoMatch { stream, pattern }),
        }
    }
    failures
}

fn check_pointers<'r>(
    run: &'r Run,
    identity: Option<&'r Identity>,
    document: &serde_json::Value,
) -> Vec<CheckFailure<'r>> {
    let mut failures = Vec::new();
    let mismatch =
        |pointer: &'r String, actual: Option<&serde_json::Value>, expected| CheckFailure::Pointer {
            pointer,
            actual: actual.cloned(),
            expected,
        };
    for (pointer, expected) in &run.json {
        match document.pointer(pointer) {
            Some(actual) if actual == expected => {}
            actual => failures.push(mismatch(pointer, actual, Expected::Value(expected))),
        }
    }
    for (pointer, pattern) in &run.json_matches {
        let actual = document.pointer(pointer);
        match actual
            .and_then(serde_json::Value::as_str)
            .map(|text| pattern.find(text))
        {
            Some(Some(fields)) => {
                failures.extend(check_fields(ShownIn::Pointer(pointer), fields, identity));
            }
            Some(None) | None => failures.push(mismatch(pointer, actual, Expected::Match(pattern))),
        }
    }
    for (pointer, &field) in &run.identity {
        match (expected(identity, field), document.pointer(pointer)) {
            (Ok(value), Some(actual)) if value.in_json(actual) => {}
            (Ok(value), actual) => {
                failures.push(mismatch(pointer, actual, Expected::Field { field, value }));
            }
            (Err(failure), _) => failures.push(failure),
        }
    }
    failures
}

fn check_files<'r>(run: &'r Run, document: &serde_json::Value) -> Vec<CheckFailure<'r>> {
    let mut failures = Vec::new();
    for pointer in &run.json_files {
        let not_a_path = |actual: Option<&serde_json::Value>| CheckFailure::Pointer {
            pointer,
            actual: actual.cloned(),
            expected: Expected::Path,
        };
        let values = values_at(document, pointer);
        if values.is_empty() {
            failures.push(not_a_path(None));
        }
        for value in values {
            match value {
                serde_json::Value::String(path) if Path::new(path).exists() => {}
                serde_json::Value::String(path) => failures.push(CheckFailure::NoFile {
                    path: path.clone(),
                    pointer,
                }),
                serde_json::Value::Null => {}
                other => failures.push(not_a_path(Some(other))),
            }
        }
    }
    failures
}

fn values_at<'a>(document: &'a serde_json::Value, pointer: &str) -> Vec<&'a serde_json::Value> {
    let wildcard = (pointer.match_indices('/')).find_map(|(at, _)| {
        let rest = &pointer[at + 1..];
        (rest == "*" || rest.starts_with("*/")).then_some(at)
    });
    let Some(at) = wildcard else {
        return document.pointer(pointer).into_iter().collect();
    };
    match document.pointer(&pointer[..at]) {
        Some(serde_json::Value::Array(items)) => (items.iter())
            .flat_map(|item| values_at(item, &pointer[at + 2..]))
            .collect(),
        _ => Vec::new(),
    }
}

fn expected(
    identity: Option<&Identity>,
    field: IdentityField,
) -> Result<Field<'_>, CheckFailure<'static>> {
    identity
        .map(|identity| identity.get(field))
        .ok_or(CheckFailure::NoIdentity { field })
}

#[derive(Clone, Copy)]
pub(super) enum Expect {
    Present,
    Absent,
}

impl Expect {
    pub(super) fn failures(self, paths: &[impl AsRef<Path>]) -> Vec<CheckFailure<'_>> {
        paths
            .iter()
            .map(AsRef::as_ref)
            .filter_map(|path| match (self, path.exists()) {
                (Expect::Present, false) => Some(CheckFailure::Absent(path)),
                (Expect::Absent, true) => Some(CheckFailure::Present(path)),
                _ => None,
            })
            .collect()
    }
}
