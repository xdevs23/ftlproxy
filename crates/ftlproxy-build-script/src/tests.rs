// SPDX-License-Identifier: GPL-3.0-only

use std::fs;

use quote::quote;
use tempfile::TempDir;

use super::*;

const WORKSPACE: &str = r#"
[workspace]
members = ["crates/composer"]

[workspace.dependencies]
alpha-driver = { path = "crates/alpha-driver" }
beta-driver = { path = "crates/beta-driver" }
plain = { path = "crates/plain" }
serde = { version = "=1.0.229", features = ["derive"] }
toml = "=0.9.12"
"#;

fn workspace(files: &[(&str, &str)]) -> TempDir {
    let root = TempDir::new().unwrap();
    for (path, text) in files {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    root
}

fn composer(dependencies: &str) -> String {
    format!("[package]\nname = \"composer\"\n\n[dependencies]\n{dependencies}")
}

fn composer_dir(root: &TempDir) -> PathBuf {
    root.path().join("crates/composer")
}

#[test]
fn every_local_dependency_with_a_register_module_is_registered_in_the_order_of_names() {
    let manifest = composer(
        "beta-driver.workspace = true\nserde.workspace = true\nalpha-driver.workspace = true\n\
         plain.workspace = true\ndirect = { path = \"../direct\" }\ntoml = \"=0.9.12\"\n",
    );
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        ("crates/composer/Cargo.toml", &manifest),
        ("crates/alpha-driver/src/register.rs", ""),
        ("crates/beta-driver/src/register.rs", ""),
        ("crates/direct/src/register.rs", ""),
        ("crates/plain/src/lib.rs", ""),
    ]);

    let registrations = Registrations::discover(&composer_dir(&root)).unwrap();

    let expected = quote! {
        registrations! { AlphaDriver => alpha_driver, BetaDriver => beta_driver, Direct => direct }
    };
    assert_eq!(registrations.source(), expected.to_string());
    let crates = composer_dir(&root);
    assert_eq!(
        registrations.watched(),
        [
            root.path().join("Cargo.toml"),
            crates.join("Cargo.toml"),
            root.path().join("crates/alpha-driver/src/register.rs"),
            root.path().join("crates/beta-driver/src/register.rs"),
            crates.join("../direct/src/register.rs"),
            root.path().join("crates/plain/src"),
        ]
    );
}

#[test]
fn a_crate_without_a_registered_dependency_registers_nothing() {
    let manifest = composer("plain.workspace = true\nserde.workspace = true\n");
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        ("crates/composer/Cargo.toml", &manifest),
        ("crates/alpha-driver/src/register.rs", ""),
        ("crates/plain/src/lib.rs", ""),
    ]);

    let registrations = Registrations::discover(&composer_dir(&root)).unwrap();

    assert_eq!(
        registrations.source(),
        quote! { registrations! {} }.to_string()
    );
}

#[test]
fn a_crate_without_dependencies_registers_nothing() {
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        (
            "crates/composer/Cargo.toml",
            "[package]\nname = \"composer\"\n",
        ),
    ]);

    let registrations = Registrations::discover(&composer_dir(&root)).unwrap();

    assert_eq!(
        registrations.source(),
        quote! { registrations! {} }.to_string()
    );
}

#[test]
fn removing_the_line_of_a_dependency_removes_its_registration() {
    let both = composer("alpha-driver.workspace = true\nbeta-driver.workspace = true\n");
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        ("crates/composer/Cargo.toml", &both),
        ("crates/alpha-driver/src/register.rs", ""),
        ("crates/beta-driver/src/register.rs", ""),
    ]);
    let before = Registrations::discover(&composer_dir(&root)).unwrap();
    fs::write(
        composer_dir(&root).join("Cargo.toml"),
        composer("beta-driver.workspace = true\n"),
    )
    .unwrap();

    let after = Registrations::discover(&composer_dir(&root)).unwrap();

    assert_eq!(
        before.source(),
        quote! { registrations! { Alpha => alpha_driver, Beta => beta_driver } }.to_string()
    );
    assert_eq!(
        after.source(),
        quote! { registrations! { BetaDriver => beta_driver } }.to_string()
    );
}

#[test]
fn a_dependency_that_the_workspace_does_not_list_is_refused() {
    let manifest = composer("missing.workspace = true\n");
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        ("crates/composer/Cargo.toml", &manifest),
    ]);

    let error = Registrations::discover(&composer_dir(&root)).unwrap_err();

    assert!(
        matches!(
            &error,
            RegistrationsUnread::WorkspaceDependencyMissing { name, workspace_manifest }
                if name == "missing" && *workspace_manifest == root.path().join("Cargo.toml")
        ),
        "{error:?}"
    );
}

#[test]
fn a_crate_without_a_manifest_is_refused() {
    let root = workspace(&[("Cargo.toml", WORKSPACE)]);

    let error = Registrations::discover(&composer_dir(&root)).unwrap_err();

    assert!(
        matches!(&error, RegistrationsUnread::ReadManifest { path, .. }
            if *path == composer_dir(&root).join("Cargo.toml")),
        "{error:?}"
    );
}

#[test]
fn a_manifest_that_is_not_toml_is_refused() {
    let root = workspace(&[
        ("Cargo.toml", WORKSPACE),
        ("crates/composer/Cargo.toml", "[package\n"),
    ]);

    let error = Registrations::discover(&composer_dir(&root)).unwrap_err();

    assert!(
        matches!(&error, RegistrationsUnread::ParseManifest { path, .. }
            if *path == composer_dir(&root).join("Cargo.toml")),
        "{error:?}"
    );
}

#[test]
fn a_crate_outside_a_workspace_is_refused() {
    let root = workspace(&[("crates/composer/Cargo.toml", &composer(""))]);

    let error = Registrations::discover(&composer_dir(&root)).unwrap_err();

    assert!(
        matches!(&error, RegistrationsUnread::NoWorkspace { crate_dir }
            if *crate_dir == composer_dir(&root)),
        "{error:?}"
    );
}

fn variants(names: &[&str]) -> Vec<String> {
    variant_names(
        &names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    )
}

#[test]
fn the_variant_of_a_lone_crate_is_its_name_in_upper_camel_case() {
    for (name, variant) in [
        ("ftlproxy-alpha", "FtlproxyAlpha"),
        ("alpha_beta-gamma", "AlphaBetaGamma"),
        ("alpha", "Alpha"),
    ] {
        assert_eq!(variants(&[name]), [variant]);
    }
    assert_eq!(variants(&[]), Vec::<String>::new());
}

#[test]
fn the_variants_of_crates_named_after_one_scheme_are_the_words_that_tell_them_apart() {
    let hosts = [
        "ftlproxy-alpha-host",
        "ftlproxy-beta-host",
        "ftlproxy-gamma-host",
    ];
    assert_eq!(variants(&hosts), ["Alpha", "Beta", "Gamma"]);
    assert_eq!(
        variants(&["ftlproxy-alpha", "ftlproxy-beta"]),
        ["Alpha", "Beta"]
    );
    assert_eq!(
        variants(&["ftlproxy-host", "ftlproxy-alpha-host"]),
        ["Host", "AlphaHost"]
    );
    let unshared = ["alpha-driver", "beta-driver", "direct"];
    assert_eq!(variants(&unshared), ["AlphaDriver", "BetaDriver", "Direct"]);
}

#[test]
fn the_path_of_a_crate_replaces_its_dashes() {
    assert_eq!(crate_ident("ftlproxy-alpha-host"), "ftlproxy_alpha_host");
}

#[test]
fn a_variant_keeps_the_shared_words_before_a_word_that_starts_with_a_digit() {
    assert_eq!(
        variants(&["ftlproxy-3d", "ftlproxy-gl"]),
        ["Ftlproxy3d", "FtlproxyGl"]
    );
    assert_eq!(
        variants(&["ftlproxy-gpu-3d", "ftlproxy-gpu-gl"]),
        ["Gpu3d", "GpuGl"]
    );
}
