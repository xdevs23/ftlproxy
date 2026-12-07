// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use super::*;
use crate::fixtures::{
    TestDirectory, depends, depends_as, layers, layers_with_directories, open_rules,
};
use crate::layers::Layer;
use crate::metadata::{Crate, Role};

#[test]
fn rust_files_below_the_directory_are_read_in_the_order_of_their_paths() {
    let directory = TestDirectory::with(
        "read",
        &[
            ("src/lib.rs", "mod inner;"),
            ("src/inner/mod.rs", "// inner"),
            ("tests/all.rs", "// test"),
            ("build.rs", "fn main() {}"),
            ("README.md", "not Rust"),
        ],
    );

    let files = read_rust_files(directory.path()).expect("the files are readable");

    let paths: Vec<_> = files
        .iter()
        .map(|file| {
            file.path
                .strip_prefix(directory.path())
                .expect("below the directory")
        })
        .collect();
    assert_eq!(
        paths,
        [
            Path::new("build.rs"),
            Path::new("src/inner/mod.rs"),
            Path::new("src/lib.rs"),
            Path::new("tests/all.rs"),
        ]
    );
    assert_eq!(files[2].text, "mod inner;");
}

#[test]
fn missing_directory_is_a_read_error_with_its_path() {
    let directory = TestDirectory::with("none", &[]);
    let absent = directory.path().join("absent");

    let error = read_rust_files(&absent).expect_err("the directory does not exist");

    assert!(matches!(error, Error::Read { path, .. } if path == absent));
}

#[test]
fn check_applies_the_rules_to_the_crates_of_the_workspace_by_their_layers() {
    let directory = TestDirectory::with(
        "check",
        &[
            ("worker/src/lib.rs", "// The first driver."),
            ("program/src/lib.rs", "// The first driver."),
            ("driver/src/lib.rs", "// The first driver."),
        ],
    );
    let member = |name: &str| {
        (
            name.to_owned(),
            Crate {
                directory: directory.path().join(name),
                roots: vec![directory.path().join(name).join("src/lib.rs")],
                role: Role::Shipped,
                features: BTreeMap::new(),
            },
        )
    };
    let workspace = Workspace {
        crates: ["worker", "program", "driver"].map(member).into(),
        path_entries: BTreeMap::new(),
        edges: Vec::new(),
        feature_requests: Vec::new(),
    };
    let layers = layers(open_rules());

    let findings = check(&workspace, &layers).expect("the sources are readable");

    assert!(findings.failed());
    assert_eq!(
        findings
            .vendor_mentions
            .iter()
            .map(|mention| (&mention.found_in, mention.vendor.as_str()))
            .collect::<Vec<_>>(),
        [(
            &FoundIn::Crate {
                name: "worker".to_owned(),
                layer: Layer::Worker
            },
            "first"
        )]
    );
    assert_eq!(
        findings
            .missing_forbids
            .iter()
            .map(|missing| missing.crate_name.as_str())
            .collect::<Vec<_>>(),
        ["driver", "program", "worker"]
    );
}

fn empty_workspace() -> Workspace {
    Workspace {
        crates: BTreeMap::new(),
        path_entries: BTreeMap::new(),
        edges: Vec::new(),
        feature_requests: Vec::new(),
    }
}

#[test]
fn listed_directory_that_names_a_vendor_fails_with_the_directory_named() {
    let directory = TestDirectory::with(
        "listed",
        &[
            ("module/driver/lib.rs", "fn open() {}\n"),
            ("module/driver/forward.rs", "Vendor::First(_) => {}\n"),
        ],
    );
    let layers = layers_with_directories(open_rules(), directory.path(), &["module/driver"]);

    let findings = check(&empty_workspace(), &layers).expect("the sources are readable");

    assert!(findings.failed());
    assert_eq!(
        findings
            .vendor_mentions
            .iter()
            .map(|mention| (&mention.found_in, &mention.path, mention.vendor.as_str()))
            .collect::<Vec<_>>(),
        [(
            &FoundIn::Directory("module/driver".into()),
            &directory.path().join("module/driver/forward.rs"),
            "first"
        )]
    );
}

#[test]
fn every_file_of_a_listed_directory_is_read() {
    let directory = TestDirectory::with(
        "every-file",
        &[
            ("module/driver/shim.c", "/* First. */\n"),
            ("module/driver/shim.h", "int first_open(void);\n"),
            ("module/driver/driver.mk", "# for the first driver\n"),
            ("module/Kbuild", "obj-m := first.o\n"),
        ],
    );
    let layers = layers_with_directories(open_rules(), directory.path(), &["module"]);

    let findings = check(&empty_workspace(), &layers).expect("the sources are readable");

    let mut paths: Vec<_> = (findings.vendor_mentions.iter())
        .map(|mention| mention.path.strip_prefix(directory.path()).unwrap())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            Path::new("module/Kbuild"),
            Path::new("module/driver/driver.mk"),
            Path::new("module/driver/shim.c"),
            Path::new("module/driver/shim.h"),
        ]
    );
}

#[test]
fn file_of_a_listed_directory_that_is_not_text_fails_to_read() {
    let directory = TestDirectory::with("binary", &[]);
    let module = directory.path().join("module");
    fs::create_dir(&module).unwrap();
    fs::write(module.join("shim.o"), [0xff, 0xfe, 0x00]).unwrap();
    let layers = layers_with_directories(open_rules(), directory.path(), &["module"]);

    let error = check(&empty_workspace(), &layers).expect_err("the file is not text");

    assert!(matches!(error, Error::Read { path, .. } if path == module.join("shim.o")));
}

#[test]
fn listed_directory_without_a_vendor_name_passes() {
    let directory = TestDirectory::with("clean", &[("module/driver/lib.rs", "fn open() {}\n")]);
    let layers = layers_with_directories(open_rules(), directory.path(), &["module"]);

    let findings = check(&empty_workspace(), &layers).expect("the sources are readable");

    assert!(!findings.failed());
}

#[test]
fn listed_directory_that_does_not_exist_fails() {
    let directory = TestDirectory::with("missing", &[]);
    let layers = layers_with_directories(open_rules(), directory.path(), &["module/driver"]);

    let findings = check(&empty_workspace(), &layers).expect("the absence is no read error");

    assert!(findings.failed());
    assert_eq!(
        findings.missing_directories,
        [PathBuf::from("module/driver")]
    );
}

#[test]
fn findings_do_not_fail_when_there_are_none() {
    let findings = Findings {
        missing_forbids: Vec::new(),
        vendor_mentions: Vec::new(),
        missing_directories: Vec::new(),
        missing_registrations: Vec::new(),
    };

    assert!(!findings.failed());
}

fn crates_in(directory: &TestDirectory, names: &[&str]) -> BTreeMap<String, Crate> {
    names
        .iter()
        .map(|&name| {
            let member = Crate {
                directory: directory.path().join(name),
                roots: Vec::new(),
                role: Role::Shipped,
                features: BTreeMap::new(),
            };
            (name.to_owned(), member)
        })
        .collect()
}

#[test]
fn vendor_crate_that_a_listing_crate_depends_on_without_a_register_module_is_missing() {
    let directory = TestDirectory::with(
        "registrations",
        &[
            (
                "driver/src/register.rs",
                "pub type Vendor = crate::Driver;\n",
            ),
            ("worker/src/lib.rs", ""),
        ],
    );
    let workspace = Workspace {
        crates: crates_in(&directory, &["program", "driver", "other-driver", "worker"]),
        path_entries: BTreeMap::new(),
        edges: vec![
            depends("program", "driver"),
            depends("program", "other-driver"),
            depends("program", "worker"),
        ],
        feature_requests: Vec::new(),
    };

    let findings = check(&workspace, &layers(open_rules())).expect("the sources are readable");

    assert!(findings.failed());
    assert_eq!(
        findings.missing_registrations,
        [MissingRegistration {
            listing_crate: "program".to_owned(),
            crate_name: "other-driver".to_owned(),
            path: directory.path().join("other-driver/src/register.rs"),
        }]
    );
}

#[test]
fn vendor_crate_that_only_tests_or_other_crates_depend_on_needs_no_register_module() {
    let directory = TestDirectory::with("unregistered", &[("worker/src/lib.rs", "")]);
    let workspace = Workspace {
        crates: crates_in(&directory, &["program", "worker", "driver"]),
        path_entries: BTreeMap::new(),
        edges: vec![
            depends_as("program", "driver", &[Kind::Dev]),
            depends("worker", "driver"),
        ],
        feature_requests: Vec::new(),
    };

    let findings = check(&workspace, &layers(open_rules())).expect("the sources are readable");

    assert_eq!(findings.missing_registrations, []);
}
