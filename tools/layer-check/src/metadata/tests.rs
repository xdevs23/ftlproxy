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
        role: Role::Shipped,
        features: BTreeMap::new(),
    }
}

#[test]
fn kinds_of_one_dependency_are_merged_and_other_crates_are_left_out() {
    let json = r#"{
        "workspace_root": "/w",
        "packages": [
            {"name": "app", "features": {}, "manifest_path": "/w/app/Cargo.toml", "targets": [],
             "dependencies": [
                {"name": "lib", "kind": null, "features": [], "uses_default_features": false},
                {"name": "lib", "kind": "dev", "features": [], "uses_default_features": false},
                {"name": "app", "kind": "dev", "features": [], "uses_default_features": false},
                {"name": "serde", "kind": null, "features": [], "uses_default_features": false}
            ]},
            {"name": "lib", "features": {}, "manifest_path": "/w/lib/Cargo.toml", "targets": [],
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
            feature_requests: Vec::new(),
        }
    );
}

#[test]
fn build_dependency_has_the_kind_build() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "features": {}, "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [{"name": "lib", "kind": "build", "features": [], "uses_default_features": false}]},
        {"name": "lib", "features": {}, "manifest_path": "/w/lib/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(workspace.edges, [depends_as("app", "lib", &[Kind::Build])]);
}

#[test]
fn edges_are_sorted_by_dependent_crate_and_then_by_dependency() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "zeta", "features": {}, "manifest_path": "/w/zeta/Cargo.toml", "targets": [], "dependencies": [{"name": "alpha", "kind": null, "features": [], "uses_default_features": false}]},
        {"name": "beta", "features": {}, "manifest_path": "/w/beta/Cargo.toml", "targets": [], "dependencies": [
            {"name": "zeta", "kind": null, "features": [], "uses_default_features": false},
            {"name": "alpha", "kind": null, "features": [], "uses_default_features": false}
        ]},
        {"name": "alpha", "features": {}, "manifest_path": "/w/alpha/Cargo.toml", "targets": [], "dependencies": []}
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
        {"name": "app", "features": {}, "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [{"name": "lib", "kind": "normal", "features": [], "uses_default_features": false}]},
        {"name": "lib", "features": {}, "manifest_path": "/w/lib/Cargo.toml", "targets": [], "dependencies": []}
    ]}"#;

    let error = parse(json, MANIFEST).expect_err("the kind is none of null, build, dev");

    assert!(matches!(error, Error::Parse(_)));
}

#[test]
fn manifest_without_workspace_dependencies_has_no_path_entry() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "features": {}, "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": []}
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
        {"name": "app", "features": {}, "manifest_path": "/w/app/Cargo.toml", "dependencies": [], "targets": [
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
        {"name": "app", "features": {}, "manifest_path": "/", "targets": [], "dependencies": []}
    ]}"#;

    let error = parse(json, MANIFEST).expect_err("the manifest has no directory");

    assert!(matches!(error, Error::NoDirectory { .. }));
}

#[test]
fn role_and_features_of_a_crate_come_from_its_package() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "support", "manifest_path": "/w/support/Cargo.toml", "targets": [], "dependencies": [],
         "features": {"testing": [], "alloc": ["dep:alloc-support"]},
         "metadata": {"ftlproxy": {"role": "test"}, "docs": {"all-features": true}}},
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [],
         "features": {}, "metadata": null}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(workspace.crates["support"].role, Role::Test);
    assert_eq!(
        workspace.crates["support"].features,
        BTreeMap::from([
            ("alloc".to_owned(), BTreeSet::new()),
            ("testing".to_owned(), BTreeSet::new()),
        ])
    );
    assert_eq!(workspace.crates["app"], crate_at("/w/app", &[]));
}

#[test]
fn metadata_of_the_project_with_another_key_or_role_is_refused_with_the_package_named() {
    for metadata in [
        r#"{"ftlproxy": {"role": "test", "rank": 1}}"#,
        r#"{"ftlproxy": {"role": "fixture"}}"#,
        r#"{"ftlproxy": {}}"#,
    ] {
        let json = format!(
            r#"{{"workspace_root": "/w", "packages": [
                {{"name": "support", "manifest_path": "/w/support/Cargo.toml", "targets": [],
                  "dependencies": [], "features": {{}}, "metadata": {metadata}}}
            ]}}"#
        );

        let error = parse(&json, MANIFEST).expect_err(metadata);

        assert!(
            matches!(&error, Error::PackageMetadata { package, .. } if package == "support"),
            "{metadata}: {error}"
        );
    }
}

#[test]
fn feature_lists_name_the_features_of_the_crate_and_of_its_dependencies_by_crate_name() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [],
         "dependencies": [
            {"name": "lib", "rename": "renamed", "kind": null, "features": [],
             "uses_default_features": true},
            {"name": "serde", "kind": null, "features": [], "uses_default_features": true}
         ],
         "features": {
            "default": ["full"],
            "full": ["renamed/extra", "renamed?/weak", "dep:serde", "serde/derive"]
         }},
        {"name": "lib", "manifest_path": "/w/lib/Cargo.toml", "targets": [], "dependencies": [],
         "features": {"extra": [], "weak": []}}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    assert_eq!(
        workspace.crates["app"].features,
        BTreeMap::from([
            (
                "default".to_owned(),
                BTreeSet::from([FeatureOf::new("app", "full")])
            ),
            (
                "full".to_owned(),
                BTreeSet::from([
                    FeatureOf::new("lib", "extra"),
                    FeatureOf::new("lib", "weak"),
                    FeatureOf::new("serde", "derive"),
                ])
            ),
        ])
    );
}

#[test]
fn feature_requests_keep_the_declared_features_of_member_crates_and_the_default() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "features": {},
         "dependencies": [
            {"name": "lib", "kind": null, "features": ["extra"], "uses_default_features": true},
            {"name": "lib", "kind": "dev", "features": ["checked"],
             "uses_default_features": false},
            {"name": "serde", "kind": null, "features": ["derive"], "uses_default_features": true}
         ]},
        {"name": "lib", "manifest_path": "/w/lib/Cargo.toml", "targets": [], "features": {
            "default": [], "extra": [], "checked": []
         }, "dependencies": [
            {"name": "lib", "kind": "dev", "features": ["checked"], "uses_default_features": false}
         ]},
        {"name": "plain", "manifest_path": "/w/plain/Cargo.toml", "targets": [], "features": {},
         "dependencies": [
            {"name": "app", "kind": null, "features": [], "uses_default_features": true}
         ]}
    ]}"#;

    let workspace = parse(json, MANIFEST).expect("the metadata is valid");

    let request = |dependent: &str, kind, features: &[&str]| FeatureRequest {
        dependent: dependent.to_owned(),
        kind,
        features: (features.iter())
            .map(|feature| FeatureOf::new("lib", feature))
            .collect(),
    };
    assert_eq!(
        workspace.feature_requests,
        [
            request("app", Kind::Normal, &["default", "extra"]),
            request("app", Kind::Dev, &["checked"]),
            request("lib", Kind::Dev, &["checked"]),
        ]
    );
}

#[test]
fn feature_entry_of_a_dependency_that_the_package_does_not_have_is_refused() {
    let json = r#"{"workspace_root": "/w", "packages": [
        {"name": "app", "manifest_path": "/w/app/Cargo.toml", "targets": [], "dependencies": [],
         "features": {"full": ["lib/extra"]}}
    ]}"#;

    let error = parse(json, MANIFEST).expect_err("app has no dependency lib");

    assert!(
        matches!(
            &error,
            Error::UnknownFeatureDependency { package, feature, entry }
                if package == "app" && feature == "full" && entry == "lib/extra"
        ),
        "{error}"
    );
}
