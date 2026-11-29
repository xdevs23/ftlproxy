// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod error;
mod resolve;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use cargo_lock::Lockfile;
use ftlproxy_causes::print_failure;
use serde::Deserialize;

use error::ClosureError;
use resolve::{LockedPackages, RequestedDependency};

const LOCK_FILE: &str = "Cargo.lock";
const VERSIONS_FILE: &str = "versions.toml";

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct DependencyClosureRequest {
    lock_file: PathBuf,
    dependencies: BTreeMap<String, RequestedDependency>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_failure("ftlproxy-lock-closure", &error);
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), ClosureError> {
    let mut arguments = env::args_os().skip(1);
    let (Some(request_file), Some(out), None) =
        (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err(ClosureError::Usage);
    };
    write_dependency_closure(Path::new(&request_file), Path::new(&out))
}

fn write_dependency_closure(request_file: &Path, out: &Path) -> Result<(), ClosureError> {
    let request = fs::read_to_string(request_file).map_err(|source| ClosureError::ReadRequest {
        path: request_file.to_owned(),
        source,
    })?;
    let DependencyClosureRequest {
        lock_file,
        dependencies,
    } = toml::from_str(&request).map_err(|source| ClosureError::ParseRequest {
        path: request_file.to_owned(),
        source,
    })?;
    let lockfile = Lockfile::load(&lock_file).map_err(|source| ClosureError::ReadLock {
        path: lock_file,
        source,
    })?;

    let locked = LockedPackages::new(&lockfile);
    let requested = locked.find_requested_packages(&dependencies)?;
    let versions: BTreeMap<_, _> = requested
        .iter()
        .map(|(&name, &package)| (name, &package.version))
        .collect();
    let mut closure = lockfile.clone();
    closure.packages = locked.find_packages_needed_by(requested.into_values())?;

    let lock_path = out.join(LOCK_FILE);
    fs::write(&lock_path, closure.to_string()).map_err(|source| ClosureError::WriteLock {
        path: lock_path,
        source,
    })?;
    let versions_path = out.join(VERSIONS_FILE);
    let versions = toml::to_string(&versions).map_err(ClosureError::SerializeVersions)?;
    fs::write(&versions_path, versions).map_err(|source| ClosureError::WriteVersions {
        path: versions_path,
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::process;

    use cargo_lock::Package;

    use super::*;

    const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

    struct ScratchDirectory(PathBuf);

    impl ScratchDirectory {
        fn new(test: &str) -> Self {
            let path =
                env::temp_dir().join(format!("ftlproxy-lock-closure-{}-{test}", process::id()));
            fs::create_dir(&path).expect("the scratch directory is new");
            Self(path)
        }
    }

    impl Drop for ScratchDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("the scratch directory is removable");
        }
    }

    #[test]
    fn the_written_lock_file_reads_back_as_the_needed_packages_with_their_checksums() {
        let scratch = ScratchDirectory::new("round-trip");
        let lock_file = scratch.0.join("workspace.lock");
        fs::write(
            &lock_file,
            format!(
                r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "bar",
 "unused",
]

[[package]]
name = "bar"
version = "1.0.0"
source = "{REGISTRY}"
checksum = "{}"
dependencies = [
 "foo",
]

[[package]]
name = "foo"
version = "2.0.0"
source = "{REGISTRY}"
checksum = "{}"

[[package]]
name = "unused"
version = "3.0.0"
source = "{REGISTRY}"
checksum = "{}"
"#,
                "1".repeat(64),
                "2".repeat(64),
                "3".repeat(64),
            ),
        )
        .expect("the lock file is writable");
        let request_file = scratch.0.join("request.toml");
        let lock_file_text = lock_file
            .to_str()
            .expect("the scratch path is UTF-8")
            .to_owned();
        let request = toml::Table::from_iter([
            ("lock-file".to_owned(), toml::Value::String(lock_file_text)),
            (
                "dependencies".to_owned(),
                toml::Value::Table(toml::toml! { bar = { package = "app", path = ["bar"] } }),
            ),
        ]);
        fs::write(&request_file, request.to_string()).expect("the request is writable");
        let out = scratch.0.join("out");
        fs::create_dir(&out).expect("the output directory is new");

        write_dependency_closure(&request_file, &out).expect("the request resolves");

        let workspace = Lockfile::load(&lock_file).expect("the lock file reads");
        let expected: Vec<&Package> = workspace
            .packages
            .iter()
            .filter(|package| ["bar", "foo"].contains(&package.name.as_str()))
            .collect();
        let written = Lockfile::load(out.join(LOCK_FILE)).expect("the written lock file reads");
        assert_eq!(written.packages.iter().collect::<Vec<_>>(), expected);
        let versions: BTreeMap<String, String> = toml::from_str(
            &fs::read_to_string(out.join(VERSIONS_FILE)).expect("the versions file reads"),
        )
        .expect("the versions file is TOML");
        assert_eq!(
            versions,
            BTreeMap::from([("bar".to_owned(), "1.0.0".to_owned())])
        );
    }
}
