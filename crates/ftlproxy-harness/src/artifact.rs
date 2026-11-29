// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

use ftlproxy_report::NextStep;
use serde::{Deserialize, Serialize};

use crate::evidence::{EvidenceFileError, sha256_of_file};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Artifact {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub kind: MediaKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MediaKind {
    Image,
    Video,
    Text,
    Other,
}

impl MediaKind {
    fn of(path: &Path) -> MediaKind {
        let extension = (path.extension().and_then(OsStr::to_str)).map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "avif") => MediaKind::Image,
            Some("webm" | "mp4" | "m4v" | "ogv") => MediaKind::Video,
            Some("txt" | "log" | "json" | "jsonl" | "toml" | "csv") => MediaKind::Text,
            _ => MediaKind::Other,
        }
    }
}

#[derive(Debug)]
pub(crate) enum ArtifactError {
    DirUnreadable { dir: PathBuf, source: io::Error },
    TypeUnreadable { file: PathBuf, source: io::Error },
    PathNotUtf8(PathBuf),
    Unhashed(EvidenceFileError),
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArtifactError::DirUnreadable { dir: path, .. }
            | ArtifactError::TypeUnreadable { file: path, .. } => write!(f, "{}", path.display()),
            ArtifactError::PathNotUtf8(file) => write!(f, "{} is not UTF-8", file.display()),
            ArtifactError::Unhashed(_) => f.write_str("cannot hash a file of the share out"),
        }
    }
}

impl Error for ArtifactError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ArtifactError::DirUnreadable { source, .. }
            | ArtifactError::TypeUnreadable { source, .. } => Some(source),
            ArtifactError::PathNotUtf8(_) => None,
            ArtifactError::Unhashed(error) => Some(error),
        }
    }
}

impl NextStep for ArtifactError {
    fn next_step(&self) -> &'static str {
        match self {
            ArtifactError::DirUnreadable { .. } | ArtifactError::TypeUnreadable { .. } => {
                "check that the harness may read the share out of the run directory"
            }
            ArtifactError::PathNotUtf8(_) => {
                "name each file that the guest writes into the share out in UTF-8"
            }
            ArtifactError::Unhashed(error) => error.next_step(),
        }
    }
}

pub(crate) fn list_artifacts(out: &Path) -> Result<Vec<Artifact>, ArtifactError> {
    let mut artifacts = Vec::new();
    list_into(out, Path::new(""), &mut artifacts)?;
    artifacts.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(artifacts)
}

fn list_into(
    out: &Path,
    relative: &Path,
    artifacts: &mut Vec<Artifact>,
) -> Result<(), ArtifactError> {
    let dir = out.join(relative);
    let unreadable = |source| ArtifactError::DirUnreadable {
        dir: dir.clone(),
        source,
    };
    for entry in fs::read_dir(&dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let path = relative.join(entry.file_name());
        let file = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|source| ArtifactError::TypeUnreadable {
                file: file.clone(),
                source,
            })?;
        if file_type.is_dir() {
            list_into(out, &path, artifacts)?;
        } else if file_type.is_file() {
            if path.to_str().is_none() {
                return Err(ArtifactError::PathNotUtf8(file));
            }
            let (sha256, bytes) = sha256_of_file(&file).map_err(ArtifactError::Unhashed)?;
            artifacts.push(Artifact {
                kind: MediaKind::of(&path),
                path,
                bytes,
                sha256,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::evidence::sha256;

    #[test]
    fn the_regular_files_of_the_share_are_listed_with_their_size_hash_and_kind() {
        let out = tempfile::tempdir().unwrap();
        let files = [
            ("frames/0001.PNG", "first frame"),
            ("frames/0002.png", "second frame"),
            ("game.webm", "recording"),
            ("step-00-render.json", "{}"),
            ("trace.bin", ""),
        ];
        for (path, content) in files {
            let file = out.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        fs::create_dir(out.path().join("empty")).unwrap();
        symlink("/etc/hostname", out.path().join("host.txt")).unwrap();
        let artifacts = list_artifacts(out.path()).unwrap();
        let kinds = [
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::Video,
            MediaKind::Text,
            MediaKind::Other,
        ];
        let expected: Vec<Artifact> = (files.iter().zip(kinds))
            .map(|((path, content), kind)| Artifact {
                path: path.into(),
                bytes: content.len() as u64,
                sha256: sha256(content.as_bytes()),
                kind,
            })
            .collect();
        assert_eq!(artifacts, expected);
    }

    #[test]
    fn a_file_whose_path_is_no_utf8_cannot_be_listed() {
        let out = tempfile::tempdir().unwrap();
        let name = OsString::from_vec(b"frame-\xff.png".to_vec());
        fs::write(out.path().join(name), "frame").unwrap();
        let refused = list_artifacts(out.path());
        assert!(
            matches!(&refused, Err(ArtifactError::PathNotUtf8(file)) if file.starts_with(out.path())),
            "{refused:?}"
        );
    }
}
