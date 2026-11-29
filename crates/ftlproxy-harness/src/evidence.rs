// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt::{self, Write as _};
use std::fs::{self, File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ftlproxy_report::NextStep;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::next_step::FILE_DIR_WRITABLE;
use time::OffsetDateTime;
use time::macros::format_description;

#[derive(Debug)]
pub(crate) enum EvidenceFileError {
    Unreadable {
        file: PathBuf,
        source: io::Error,
    },
    Invalid {
        file: PathBuf,
        source: serde_json::Error,
    },
    Unserializable {
        file: PathBuf,
        source: serde_json::Error,
    },
    Unwritable {
        file: PathBuf,
        source: io::Error,
    },
    SiblingUncreatable {
        dir: PathBuf,
        source: io::Error,
    },
    NoDirectory(PathBuf),
}

impl fmt::Display for EvidenceFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvidenceFileError::Unreadable { file, .. }
            | EvidenceFileError::Invalid { file, .. }
            | EvidenceFileError::Unserializable { file, .. }
            | EvidenceFileError::Unwritable { file, .. } => write!(f, "{}", file.display()),
            EvidenceFileError::SiblingUncreatable { dir, .. } => {
                write!(f, "cannot create a new file in {}", dir.display())
            }
            EvidenceFileError::NoDirectory(file) => {
                write!(f, "{} has no directory", file.display())
            }
        }
    }
}

impl Error for EvidenceFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            EvidenceFileError::Unreadable { source, .. }
            | EvidenceFileError::Unwritable { source, .. }
            | EvidenceFileError::SiblingUncreatable { source, .. } => Some(source),
            EvidenceFileError::Invalid { source, .. }
            | EvidenceFileError::Unserializable { source, .. } => Some(source),
            EvidenceFileError::NoDirectory(_) => None,
        }
    }
}

impl NextStep for EvidenceFileError {
    fn next_step(&self) -> &'static str {
        match self {
            EvidenceFileError::Unreadable { .. } => {
                "check that the file exists and that the harness may read it"
            }
            EvidenceFileError::Invalid { .. } => {
                "check that the file is whole and that a harness of this tree wrote it"
            }
            EvidenceFileError::Unserializable { .. } => {
                "this is a defect of the harness: keep this line, which names the file whose value it cannot write as JSON"
            }
            EvidenceFileError::Unwritable { .. } | EvidenceFileError::SiblingUncreatable { .. } => {
                FILE_DIR_WRITABLE
            }
            EvidenceFileError::NoDirectory(_) => "name the file by a path inside a directory",
        }
    }
}

pub(crate) fn utc_now_for_dir_name() -> String {
    let format = format_description!("[year][month][day]T[hour][minute][second]Z");
    (OffsetDateTime::now_utc().format(format))
        .expect("a time in UTC has every component of the format, and a String takes any text")
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

pub(crate) fn sha256_of_file(path: &Path) -> Result<(String, u64), EvidenceFileError> {
    let unreadable = |source| EvidenceFileError::Unreadable {
        file: path.to_owned(),
        source,
    };
    let mut file = File::open(path).map_err(unreadable)?;
    let mut hasher = Sha256::new();
    let bytes = io::copy(&mut file, &mut hasher).map_err(unreadable)?;
    Ok((to_hex(&hasher.finalize()), bytes))
}

fn to_hex(digest: &[u8]) -> String {
    digest.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("writing to a String never fails");
        hex
    })
}

fn to_json(path: &Path, value: &impl Serialize) -> Result<Vec<u8>, EvidenceFileError> {
    let mut json =
        serde_json::to_vec_pretty(value).map_err(|source| EvidenceFileError::Unserializable {
            file: path.to_owned(),
            source,
        })?;
    json.push(b'\n');
    Ok(json)
}

fn unwritable(file: &Path) -> impl FnOnce(io::Error) -> EvidenceFileError {
    move |source| EvidenceFileError::Unwritable {
        file: file.to_owned(),
        source,
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), EvidenceFileError> {
    fs::write(path, to_json(path, value)?).map_err(unwritable(path))
}

pub(crate) fn write_json_atomically(
    path: &Path,
    value: &impl Serialize,
) -> Result<(), EvidenceFileError> {
    let dir = (path.parent()).ok_or_else(|| EvidenceFileError::NoDirectory(path.to_owned()))?;
    let mut file = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o666))
        .tempfile_in(dir)
        .map_err(|source| EvidenceFileError::SiblingUncreatable {
            dir: dir.to_owned(),
            source,
        })?;
    file.write_all(&to_json(path, value)?)
        .map_err(unwritable(path))?;
    let _file = file
        .persist(path)
        .map_err(|persist| unwritable(path)(persist.error))?;
    Ok(())
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, EvidenceFileError> {
    let json = fs::read(path).map_err(|source| EvidenceFileError::Unreadable {
        file: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&json).map_err(|source| EvidenceFileError::Invalid {
        file: path.to_owned(),
        source,
    })
}
