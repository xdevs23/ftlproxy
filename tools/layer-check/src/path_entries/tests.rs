// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use super::*;
use crate::fixtures::workspace_of;

#[test]
fn crate_with_an_entry_of_its_directory_passes() {
    assert_eq!(check(&workspace_of(&["kept", "new"])), []);
}

#[test]
fn crate_without_an_entry_is_found() {
    let mut workspace = workspace_of(&["kept", "new"]);
    assert!(workspace.path_entries.remove("new").is_some());

    assert_eq!(
        check(&workspace),
        [PathEntryProblem::Missing {
            crate_name: "new".to_owned(),
        }]
    );
}

#[test]
fn crate_whose_entry_has_another_path_is_found_with_both_paths() {
    let mut workspace = workspace_of(&["kept", "new"]);
    let other = PathBuf::from("/w/crates/other");
    assert!(
        workspace
            .path_entries
            .insert("new".to_owned(), other.clone())
            .is_some()
    );

    assert_eq!(
        check(&workspace),
        [PathEntryProblem::Elsewhere {
            crate_name: "new".to_owned(),
            entry: other,
            directory: workspace.crates["new"].directory.clone(),
        }]
    );
}
