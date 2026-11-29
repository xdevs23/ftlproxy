// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use super::*;

const ROOT: &str = "src/lib.rs";

fn find(files: &[(&str, &str)], roots: &[&str]) -> Result<Vec<MissingForbid>, Error> {
    let files: BTreeMap<PathBuf, String> = files
        .iter()
        .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
        .collect();
    let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
    find_missing_forbids("krate", &roots, &mut |path: &Path| {
        Ok(files.get(path).cloned())
    })
}

fn missing_roots(files: &[(&str, &str)], roots: &[&str]) -> Vec<PathBuf> {
    find(files, roots)
        .expect("the files are Rust code")
        .into_iter()
        .map(|missing| missing.root)
        .collect()
}

fn root_missing(text: &str) -> bool {
    !missing_roots(&[(ROOT, text)], &[ROOT]).is_empty()
}

#[test]
fn root_without_a_forbid_is_found_with_the_crate_and_the_file() {
    let files = [(ROOT, "pub fn add(a: u8, b: u8) -> u8 { a + b }")];

    let found = find(&files, &[ROOT]).expect("Rust code");

    assert_eq!(
        found,
        [MissingForbid {
            crate_name: "krate".to_owned(),
            root: ROOT.into(),
        }]
    );
}

#[test]
fn root_with_the_forbid_is_not_found() {
    assert!(!root_missing(
        "#![forbid(unsafe_code)]\npub fn nothing() {}"
    ));
    assert!(!root_missing(
        "//! Docs.\n#![no_std]\n#![forbid(missing_docs, unsafe_code)]\n"
    ));
}

#[test]
fn root_with_another_attribute_than_the_inner_forbid_is_found() {
    for attribute in [
        "#![deny(unsafe_code)]",
        "#![allow(unsafe_code)]",
        "#![forbid(missing_docs)]",
        "#[forbid(unsafe_code)]",
        "#![cfg_attr(test, forbid(unsafe_code))]",
    ] {
        assert!(
            root_missing(&format!("{attribute}\nfn item() {{}}")),
            "{attribute}"
        );
    }
}

#[test]
fn forbid_in_a_nested_item_is_no_forbid_of_the_root() {
    assert!(root_missing("mod inner { #![forbid(unsafe_code)] }"));
}

#[test]
fn crate_with_unsafe_code_anywhere_needs_no_forbid() {
    for code in [
        "fn read(pointer: *const u8) -> u8 { unsafe { *pointer } }",
        "unsafe fn read(pointer: *const u8) -> u8 { *pointer }",
        "unsafe impl Send for Handle {}",
        "unsafe trait Zeroable {}",
        "unsafe extern \"C\" { fn getpid() -> i32; }",
        "#[unsafe(no_mangle)] fn entry() {}",
        "macro_rules! read { ($p:expr) => { unsafe { *$p } } }",
    ] {
        assert!(!root_missing(code), "{code}");
    }
}

#[test]
fn unsafe_code_in_another_file_of_the_module_tree_counts() {
    let files = [
        (ROOT, "mod native;"),
        (
            "src/native.rs",
            "fn read(p: *const u8) -> u8 { unsafe { *p } }",
        ),
    ];

    assert_eq!(missing_roots(&files, &[ROOT]), Vec::<PathBuf>::new());
}

#[test]
fn program_without_unsafe_code_needs_the_forbid_beside_a_library_with_it() {
    let files = [
        (ROOT, "mod native;"),
        (
            "src/native.rs",
            "fn read(p: *const u8) -> u8 { unsafe { *p } }",
        ),
        ("src/main.rs", "fn main() {}"),
    ];

    assert_eq!(
        missing_roots(&files, &[ROOT, "src/main.rs"]),
        [PathBuf::from("src/main.rs")]
    );
}

#[test]
fn unsafe_code_in_a_file_that_no_root_loads_does_not_count() {
    let files = [
        (ROOT, "fn add(a: u8, b: u8) -> u8 { a + b }"),
        (
            "tests/raw.rs",
            "fn read(p: *const u8) -> u8 { unsafe { *p } }",
        ),
    ];

    assert_eq!(missing_roots(&files, &[ROOT]), [PathBuf::from(ROOT)]);
}

#[test]
fn the_word_unsafe_in_a_comment_a_string_or_a_name_is_no_unsafe_code() {
    for code in [
        "// An unsafe block would do.",
        "/// Not unsafe.\nfn documented() {}",
        "fn text() -> &'static str { \"unsafe { }\" }",
        "fn text() -> &'static str { r#\"unsafe\"# }",
        "fn unsafe_code() {}",
        "#![deny(unsafe_op_in_unsafe_fn)]",
    ] {
        assert!(root_missing(code), "{code}");
    }
}

#[test]
fn crate_that_includes_a_source_may_have_unsafe_code_in_it() {
    assert!(!root_missing("mod ze { include!(\"ze.rs\"); }"));
    assert!(root_missing(
        "const TEXT: &str = include_str!(\"text.txt\");"
    ));
}

#[test]
fn only_the_roots_are_found_when_a_crate_has_several() {
    let files = [
        (ROOT, "#![forbid(unsafe_code)]"),
        ("src/main.rs", "fn main() {}"),
        ("src/helper.rs", "fn help() {}"),
    ];

    assert_eq!(
        missing_roots(&files, &[ROOT, "src/main.rs"]),
        [PathBuf::from("src/main.rs")]
    );
}

#[test]
fn file_that_is_no_rust_code_is_an_error() {
    let files = [(ROOT, "fn broken() { \"unterminated }")];

    let error = find(&files, &[ROOT]).expect_err("the string does not end");

    assert!(matches!(error, Error::Lex { .. }));
}
