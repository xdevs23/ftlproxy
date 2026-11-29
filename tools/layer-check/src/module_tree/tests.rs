// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use super::*;

const ROOT: &str = "src/lib.rs";

fn tree(files: &[(&str, &str)]) -> Result<Vec<PathBuf>, Error> {
    let files: BTreeMap<PathBuf, String> = files
        .iter()
        .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
        .collect();
    let mut read_paths = Vec::new();
    let read = &mut |path: &Path| {
        let text = files.get(path).cloned();
        if text.is_some() {
            read_paths.push(path.to_owned());
        }
        Ok(text)
    };
    let tree = read_module_tree(Path::new(ROOT), read)?;
    assert_eq!(tree.len(), read_paths.len(), "one file for each read");
    read_paths.sort();
    Ok(read_paths)
}

fn paths(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

#[test]
fn modules_are_in_files_of_their_name_or_in_mod_rs() {
    let files = [
        (ROOT, "pub mod first;\n#[cfg(test)]\nmod second;"),
        ("src/first.rs", "pub(crate) mod nested;"),
        ("src/first/nested.rs", ""),
        ("src/second/mod.rs", "mod inner;"),
        ("src/second/inner.rs", ""),
        ("src/unused.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every module has a file"),
        paths(&[
            "src/first/nested.rs",
            "src/first.rs",
            "src/lib.rs",
            "src/second/inner.rs",
            "src/second/mod.rs",
        ])
    );
}

#[test]
fn path_attribute_loads_a_file_beside_the_declaring_one_whose_modules_are_its_siblings() {
    let files = [
        (ROOT, "mod first;"),
        (
            "src/first.rs",
            "#[path = \"shared/fake.rs\"]\npub mod fake;",
        ),
        ("src/shared/fake.rs", "mod sibling;"),
        ("src/shared/sibling.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every module has a file"),
        paths(&[
            "src/first.rs",
            "src/lib.rs",
            "src/shared/fake.rs",
            "src/shared/sibling.rs",
        ])
    );
}

#[test]
fn modules_of_an_inline_module_are_in_a_directory_of_its_name() {
    let files = [
        (ROOT, "mod outer { mod inner; }"),
        ("src/outer/inner.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every module has a file"),
        paths(&["src/lib.rs", "src/outer/inner.rs"])
    );
}

#[test]
fn module_without_a_file_is_an_error_with_its_declaration() {
    let error = tree(&[(ROOT, "mod gone;")]).expect_err("no file has the module");

    assert!(matches!(
        error,
        Error::NoModuleFile { declared_in, module } if declared_in == Path::new(ROOT) && module == "gone"
    ));
}

#[test]
fn path_attribute_with_an_escape_is_an_error() {
    let error =
        tree(&[(ROOT, "#[path = \"a\\\\b.rs\"]\nmod odd;")]).expect_err("the path has an escape");

    assert!(matches!(error, Error::PathAttribute { .. }));
}

#[test]
fn cfg_attr_paths_load_every_file_that_a_configuration_selects() {
    let files = [
        (
            ROOT,
            "#[cfg_attr(target_arch = \"x86_64\", path = \"arch/x86_64.rs\")]\n\
             #[cfg_attr(all(unix, target_arch = \"aarch64\"), cfg_attr(test, path = \"arch/aarch64.rs\"))]\n\
             mod arch;",
        ),
        ("src/arch/x86_64.rs", ""),
        ("src/arch/aarch64.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every selected file exists"),
        paths(&["src/arch/aarch64.rs", "src/arch/x86_64.rs", "src/lib.rs"])
    );
}

#[test]
fn cfg_attr_path_keeps_the_default_file_when_it_exists() {
    let files = [
        (ROOT, "#[cfg_attr(unix, path = \"unix.rs\")]\nmod platform;"),
        ("src/unix.rs", ""),
        ("src/platform.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every selected file exists"),
        paths(&["src/lib.rs", "src/platform.rs", "src/unix.rs"])
    );
}

#[test]
fn cfg_attr_path_to_a_missing_file_is_an_error_with_its_declaration() {
    let error = tree(&[
        (ROOT, "#[cfg_attr(unix, path = \"unix.rs\")]\nmod platform;"),
        ("src/platform.rs", ""),
    ])
    .expect_err("no file has the module under unix");

    assert!(matches!(
        error,
        Error::NoModuleFile { declared_in, module } if declared_in == Path::new(ROOT) && module == "platform"
    ));
}

#[test]
fn cfg_attr_path_on_an_inline_module_lets_its_default_directory_be_missing() {
    let files = [
        (
            ROOT,
            "#[cfg_attr(unix, path = \"unix\")]\nmod platform { mod inner; }",
        ),
        ("src/unix/inner.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every selected file exists"),
        paths(&["src/lib.rs", "src/unix/inner.rs"])
    );
}

#[test]
fn cfg_attr_path_on_an_inline_module_to_a_missing_file_is_an_error_with_its_declaration() {
    let error = tree(&[
        (
            ROOT,
            "#[cfg_attr(unix, path = \"unix\")]\nmod platform { mod inner; }",
        ),
        ("src/platform/inner.rs", ""),
    ])
    .expect_err("no file has the module under unix");

    assert!(matches!(
        error,
        Error::NoModuleFile { declared_in, module } if declared_in == Path::new(ROOT) && module == "inner"
    ));
}

#[test]
fn path_attribute_on_an_inline_module_replaces_its_default_directory() {
    let files = [
        (ROOT, "#[path = \"other\"]\nmod platform { mod inner; }"),
        ("src/other/inner.rs", ""),
        ("src/platform/inner.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every module has a file"),
        paths(&["src/lib.rs", "src/other/inner.rs"])
    );
}

#[test]
fn a_file_that_two_cfg_attr_paths_select_is_read_once() {
    let files = [
        (
            ROOT,
            "#[cfg_attr(target_os = \"linux\", path = \"posix.rs\")]\n\
             #[cfg_attr(target_os = \"macos\", path = \"posix.rs\")]\n\
             mod platform;",
        ),
        ("src/posix.rs", "mod shared;"),
        ("src/shared.rs", ""),
    ];

    assert_eq!(
        tree(&files).expect("every selected file exists"),
        paths(&["src/lib.rs", "src/posix.rs", "src/shared.rs"])
    );
}
