// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Component, Path, PathBuf};

use super::error::BatchError;
use crate::guests::{BATCH_SOURCES, EnvironmentPathUnset};

pub(super) struct BatchSources {
    pub(super) dir: PathBuf,
}

impl BatchSources {
    pub(super) fn from_environment() -> Result<BatchSources, EnvironmentPathUnset> {
        Ok(BatchSources {
            dir: BATCH_SOURCES.read()?,
        })
    }

    pub(super) fn file(&self, path: &Path) -> Result<PathBuf, BatchError> {
        let inside = (path.components()).all(|component| matches!(component, Component::Normal(_)));
        if inside {
            Ok(self.dir.join(path))
        } else {
            Err(BatchError::OutsideRepository(path.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_the_batch_sources_stays_inside_the_repository() {
        let sources = BatchSources {
            dir: PathBuf::from("/nix/store/s-sources"),
        };
        assert_eq!(
            sources.file(Path::new("tests/plans/exec.toml")).unwrap(),
            Path::new("/nix/store/s-sources/tests/plans/exec.toml")
        );
        for outside in [
            "/etc/plan.toml",
            "../plan.toml",
            "tests/../../plan.toml",
            "./plan.toml",
        ] {
            let refused = sources.file(Path::new(outside)).err();
            assert!(
                matches!(&refused, Some(BatchError::OutsideRepository(path)) if path == Path::new(outside)),
                "{outside}: {refused:?}"
            );
        }
    }
}
