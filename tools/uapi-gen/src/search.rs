// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use crate::error::GenerateError;
use crate::utf8;

/// The directories in which clang looks for the headers of a run, in order, and the macros that
/// it defines before it reads them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeaderSearch {
    pub(crate) directories: Vec<PathBuf>,
    pub(crate) defines: Vec<String>,
}

impl HeaderSearch {
    pub(crate) fn in_directory(directory: PathBuf) -> Self {
        Self {
            directories: vec![directory],
            defines: Vec::new(),
        }
    }

    /// The first file named `header` in the directories, where clang finds the header.
    pub(crate) fn locate(&self, header: &str) -> Result<PathBuf, GenerateError> {
        self.directories
            .iter()
            .map(|directory| directory.join(header))
            .find(|path| path.is_file())
            .ok_or_else(|| GenerateError::HeaderNotFound {
                header: header.to_owned(),
                directories: self.directories.clone(),
            })
    }

    pub(crate) fn clang_args(&self) -> Result<Vec<String>, GenerateError> {
        let directories = self
            .directories
            .iter()
            .map(|directory| Ok(format!("-I{}", utf8(directory)?)));
        let defines = self.defines.iter().map(|name| Ok(format!("-D{name}")));
        directories.chain(defines).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_comes_from_the_first_directory_that_has_it() {
        let root =
            std::env::temp_dir().join(format!("ftlproxy-uapi-gen-search-{}", std::process::id()));
        for directory in ["first", "second"] {
            std::fs::create_dir_all(root.join(directory).join("drm")).unwrap();
            std::fs::write(root.join(directory).join("drm/both.h"), "").unwrap();
        }
        std::fs::write(root.join("second/drm/second.h"), "").unwrap();
        let search = HeaderSearch {
            directories: vec![root.join("first"), root.join("second")],
            defines: Vec::new(),
        };
        assert_eq!(
            search.locate("drm/both.h").unwrap(),
            root.join("first/drm/both.h")
        );
        assert_eq!(
            search.locate("drm/second.h").unwrap(),
            root.join("second/drm/second.h")
        );
        assert!(matches!(
            search.locate("drm/none.h"),
            Err(GenerateError::HeaderNotFound { .. })
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_directories_come_in_their_order_before_the_defines() {
        let search = HeaderSearch {
            directories: vec!["uapi".into(), "vendor/inc".into()],
            defines: vec!["SAMPLE_LINUX".to_owned()],
        };
        assert_eq!(
            search.clang_args().unwrap(),
            ["-Iuapi", "-Ivendor/inc", "-DSAMPLE_LINUX"]
        );
    }
}
