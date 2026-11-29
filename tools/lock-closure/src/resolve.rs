// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};

use cargo_lock::{Dependency, Lockfile, Name, Package};
use serde::Deserialize;

use crate::error::{ClosureError, NotOneMatch};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestedDependency {
    pub(crate) package: Name,
    pub(crate) path: Vec<Name>,
}

pub(crate) struct LockedPackages<'lock> {
    lockfile: &'lock Lockfile,
    by_dependency: BTreeMap<Dependency, &'lock Package>,
}

impl<'lock> LockedPackages<'lock> {
    pub(crate) fn new(lockfile: &'lock Lockfile) -> Self {
        let by_dependency = lockfile
            .packages
            .iter()
            .map(|package| (Dependency::from(package), package))
            .collect();
        Self {
            lockfile,
            by_dependency,
        }
    }

    pub(crate) fn find_requested_packages<'request>(
        &self,
        requested: &'request BTreeMap<String, RequestedDependency>,
    ) -> Result<BTreeMap<&'request str, &'lock Package>, ClosureError> {
        requested
            .iter()
            .map(|(name, dependency)| Ok((name.as_str(), self.find_requested_package(dependency)?)))
            .collect()
    }

    pub(crate) fn find_packages_needed_by(
        &self,
        packages: impl IntoIterator<Item = &'lock Package>,
    ) -> Result<Vec<Package>, ClosureError> {
        let mut pending: Vec<&Package> = packages.into_iter().collect();
        let mut needed = BTreeSet::new();
        while let Some(package) = pending.pop() {
            if needed.insert(Dependency::from(package)) {
                for dependency in &package.dependencies {
                    pending.push(self.find_package_of(dependency)?);
                }
            }
        }
        Ok(self
            .lockfile
            .packages
            .iter()
            .filter(|package| needed.contains(&Dependency::from(*package)))
            .cloned()
            .collect())
    }

    fn find_requested_package(
        &self,
        requested: &RequestedDependency,
    ) -> Result<&'lock Package, ClosureError> {
        let start = find_only(&self.lockfile.packages, |package| {
            package.name == requested.package
        })
        .map_err(|reason| ClosureError::Package {
            name: requested.package.clone(),
            reason,
        })?;
        requested.path.iter().try_fold(start, |package, name| {
            let dependency =
                find_only(&package.dependencies, |dependency| &dependency.name == name).map_err(
                    |reason| ClosureError::Dependency {
                        package: package.name.clone(),
                        dependency: name.clone(),
                        reason,
                    },
                )?;
            self.find_package_of(dependency)
        })
    }

    fn find_package_of(&self, dependency: &Dependency) -> Result<&'lock Package, ClosureError> {
        self.by_dependency
            .get(dependency)
            .copied()
            .ok_or_else(|| ClosureError::DependencyWithoutPackage(Box::new(dependency.clone())))
    }
}

fn find_only<T>(items: &[T], predicate: impl Fn(&T) -> bool) -> Result<&T, NotOneMatch> {
    let mut matching = items.iter().filter(|item| predicate(item));
    match (matching.next(), matching.next()) {
        (Some(item), None) => Ok(item),
        (None, _) => Err(NotOneMatch::Missing),
        (Some(_), Some(_)) => Err(NotOneMatch::Ambiguous),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

    fn lockfile() -> Lockfile {
        format!(
            r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "bar",
 "foo 1.0.0",
 "twice",
]

[[package]]
name = "bar"
version = "1.0.0"
source = "{REGISTRY}"
dependencies = [
 "foo 2.0.0",
]

[[package]]
name = "foo"
version = "1.0.0"
source = "{REGISTRY}"

[[package]]
name = "foo"
version = "2.0.0"
source = "{REGISTRY}"

[[package]]
name = "twice"
version = "1.0.0"
source = "{REGISTRY}"
dependencies = [
 "foo 1.0.0",
 "foo 2.0.0",
]

[[package]]
name = "unlocked"
version = "1.0.0"
dependencies = [
 "gone 1.0.0 ({REGISTRY})",
]
"#
        )
        .parse()
        .expect("the lock file is valid")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("valid name")
    }

    fn requested(package: &str, path: &[&str]) -> BTreeMap<String, RequestedDependency> {
        BTreeMap::from([(
            "requested".to_owned(),
            RequestedDependency {
                package: name(package),
                path: path.iter().copied().map(name).collect(),
            },
        )])
    }

    fn find_requested(package: &str, path: &[&str]) -> Result<String, ClosureError> {
        let lockfile = lockfile();
        let requested = requested(package, path);
        let packages = LockedPackages::new(&lockfile).find_requested_packages(&requested)?;
        Ok(packages["requested"].version.to_string())
    }

    fn needed_packages(package: &str, path: &[&str]) -> Vec<String> {
        let lockfile = lockfile();
        let locked = LockedPackages::new(&lockfile);
        let requested = requested(package, path);
        let packages = locked
            .find_requested_packages(&requested)
            .expect("the dependency resolves");
        locked
            .find_packages_needed_by(packages.into_values())
            .expect("every dependency is locked")
            .iter()
            .map(|package| format!("{} {}", package.name, package.version))
            .collect()
    }

    #[test]
    fn a_dependency_resolves_to_the_version_that_its_package_locks() {
        assert_eq!(find_requested("app", &["foo"]).expect("resolves"), "1.0.0");
    }

    #[test]
    fn a_path_resolves_each_name_among_the_dependencies_of_the_package_before_it() {
        assert_eq!(
            find_requested("app", &["bar", "foo"]).expect("resolves"),
            "2.0.0"
        );
    }

    #[test]
    fn the_needed_packages_contain_what_a_dependency_depends_on() {
        assert_eq!(needed_packages("app", &["bar"]), ["bar 1.0.0", "foo 2.0.0"]);
    }

    #[test]
    fn a_package_name_that_no_package_has_is_missing() {
        assert!(matches!(
            find_requested("absent", &[]),
            Err(ClosureError::Package {
                reason: NotOneMatch::Missing,
                ..
            })
        ));
    }

    #[test]
    fn a_package_name_that_several_packages_have_is_ambiguous() {
        assert!(matches!(
            find_requested("foo", &[]),
            Err(ClosureError::Package {
                reason: NotOneMatch::Ambiguous,
                ..
            })
        ));
    }

    #[test]
    fn a_dependency_name_that_the_package_does_not_depend_on_is_missing() {
        assert!(matches!(
            find_requested("bar", &["absent"]),
            Err(ClosureError::Dependency {
                reason: NotOneMatch::Missing,
                ..
            })
        ));
    }

    #[test]
    fn a_dependency_name_that_the_package_depends_on_twice_is_ambiguous() {
        assert!(matches!(
            find_requested("twice", &["foo"]),
            Err(ClosureError::Dependency {
                reason: NotOneMatch::Ambiguous,
                ..
            })
        ));
    }

    #[test]
    fn a_dependency_on_a_package_that_the_lock_file_lacks_fails() {
        assert!(matches!(
            find_requested("unlocked", &["gone"]),
            Err(ClosureError::DependencyWithoutPackage(_))
        ));
    }
}
