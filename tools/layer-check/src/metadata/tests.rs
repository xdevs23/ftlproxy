// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::fixtures::depends_as;

const MANIFEST: &str = r#"
[workspace]
members = ["crates/*"]

[workspace.dependencies]
lib = { path = "crates/lib" }
serde = { version = "=1.0.229", features = ["derive"] }
plain = "=1.0.0"
"#;

fn parse(json: &str, manifest: &str) -> Result<Workspace, Error> {
    Workspace::new(&Metadata::parse(json.as_bytes())?, manifest)
}

fn crate_at(directory: &str, roots: &[&str]) -> Crate {
    Crate {
        directory: directory.into(),
        roots: roots.iter().map(PathBuf::from).collect(),
    }
}

#[test]
fn kinds_of_one_dependency_are_merged_and_other_crates_are_left_out() {
    let json = r#"{
        "workspace_root": "/w",
        "packages": [
            {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [],
             "dependencies": [
                {"name": "lib", "kind": null},
                {"name": "lib", "kind": "dev"},
                {"name": "app", "kind": "dev"},
                {"name": "serde", "kind": null}
            ]},
            {"name": "lib", "manifest_path": "/w/lib/Cargo.toml", "targets": [],
             "dependencies": []}
        ]
    }"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(
        workspace,
        Workspace {
            crates: BTreeMap::from([
                ("app".to_owned(), crate_at("/w/app", &[])),
                ("lib".to_owned(), crate_at("/w/lib", &[])),
            ]),
            path_entries: BTreeMap::from([("lib".to_owned(), "/w/crates/lib".into())]),
            edges: vec![depends_as("app", "lib", &[Kind::Normal, Kind::Dev])],
        }
    );
}

#[test]
fn build_dependency_has_the_kind_build() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [{"name": "lib", "kind": "build"}]},
        {"name": "lib", "manifest_path": "/w/lib/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(workspace.edges, [depends_as("app", "lib", &[Kind::Build])]);
}

#[test]
fn edges_are_sorted_by_dependent_crate_and_then_by_dependency() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "zeta", "manifest_path": "/w/zeta/Cargo.toml", "targets": [], "dependencies": [{"name": "alpha", "kind": null}]},
        {"name": "beta", "manifest_path": "/w/beta/Cargo.toml", "targets": [], "dependencies": [
            {"name": "zeta", "kind": null},
            {"name": "alpha", "kind": null}
        ]},
        {"name": "alpha", "manifest_path": "/w/alpha/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    let pairs: Vec<_> = workspace
        .edges
        .iter()
        .map(|edge| (edge.dependent.as_str(), edge.dependency.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [("beta", "alpha"), ("beta", "zeta"), ("zeta", "alpha")]
    );
}

#[test]
fn kind_that_cargo_does_not_report_is_refused() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [{"name": "lib", "kind": "normal"}]},
        {"name": "lib", "manifest_path": "/w/lib/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let error = parse(json, MANIFEST).expect_err("the kind is none of null, build, dev");

    assert!(matches!(error, Error::Parse(_)));
}

#[test]
fn manifest_without_workspace_dependencies_has_no_path_entry() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let workspace =
        parse(json, "[workspace]\nmembers = [\"app\"]\n").expect("the manifest is valid");

    assert_eq!(workspace.path_entries, BTreeMap::new());
}

#[test]
fn manifest_without_a_workspace_is_refused() {
    let json = r#"{"workspace_root": "/w", "packages": []}"#;

    let error = parse(json, "[package]\nname = \"app\"\n")
        .expect_err("the manifest has no [workspace] table");

    assert!(matches!(error, Error::ParseManifest(_)));
}

#[test]
fn roots_of_a_crate_are_the_library_and_the_programs() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "dependencies": [], "targets": [
            {"kind": ["lib"], "src_path": "/w/app/src/lib.rs"},
            {"kind": ["bin"], "src_path": "/w/app/src/main.rs"},
            {"kind": ["test"], "src_path": "/w/app/tests/plans.rs"},
            {"kind": ["custom-build"], "src_path": "/w/app/build.rs"}
        ]}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(
        workspace.crates["app"],
        crate_at("/w/app", &["/w/app/src/lib.rs", "/w/app/src/main.rs"])
    );
}

#[test]
fn manifest_without_a_directory_is_refused() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/", "targets": [], "dependencies": []}
    ]}"#;

    let error = parse(json, MANIFEST).expect_err("the manifest has no directory");

    assert!(matches!(error, Error::NoDirectory { .. }));
}
