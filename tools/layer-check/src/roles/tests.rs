// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use super::*;
use crate::fixtures::{depends, depends_as, workspace_of};
use crate::metadata::{Edge, FeatureRequest};

fn workspace_with(tests: &[&str], featured: &[(&str, &str)], edges: Vec<Edge>) -> Workspace {
    let mut workspace = workspace_of(&["program", "worker", "support", "other-support"]);
    for name in tests {
        workspace.crates.get_mut(*name).unwrap().role = Role::Test;
    }
    for (name, feature) in featured {
        let member = workspace.crates.get_mut(*name).unwrap();
        assert!(
            member
                .features
                .insert((*feature).to_owned(), BTreeSet::new())
                .is_none()
        );
    }
    Workspace { edges, ..workspace }
}

fn turns_on(workspace: &mut Workspace, feature: &FeatureOf, turned_on: &FeatureOf) {
    let entries = (workspace.crates.get_mut(&feature.crate_name))
        .and_then(|member| member.features.get_mut(&feature.feature))
        .unwrap();
    assert!(entries.insert(turned_on.clone()));
}

fn request(dependent: &str, kind: Kind, feature: &FeatureOf) -> FeatureRequest {
    FeatureRequest {
        dependent: dependent.to_owned(),
        kind,
        features: [feature.clone()].into(),
    }
}

fn turned_on_only_for_tests(feature: &FeatureOf, tests: &[&str]) -> RoleProblem {
    RoleProblem::TestFeatureShipped {
        feature: feature.clone(),
        evidence: TestFeatureEvidence::TurnedOnOnlyForTests {
            turned_on_by: tests.iter().map(|&test| test.to_owned()).collect(),
        },
    }
}

#[test]
fn shipped_crate_may_list_a_test_crate_only_among_its_dev_dependencies() {
    let workspace = workspace_with(
        &["support", "other-support"],
        &[],
        vec![
            depends_as("program", "support", &[Kind::Dev]),
            depends_as("worker", "support", &[Kind::Normal, Kind::Dev]),
            depends_as("worker", "other-support", &[Kind::Build]),
        ],
    );

    assert_eq!(
        check(&workspace),
        [
            RoleProblem::TestCrateShipped {
                dependent: "worker".to_owned(),
                dependency: "support".to_owned(),
                kinds: [Kind::Normal].into(),
            },
            RoleProblem::TestCrateShipped {
                dependent: "worker".to_owned(),
                dependency: "other-support".to_owned(),
                kinds: [Kind::Build].into(),
            },
        ]
    );
}

#[test]
fn test_crate_may_depend_on_any_crate() {
    let workspace = workspace_with(
        &["support", "other-support"],
        &[],
        vec![
            depends("support", "other-support"),
            depends("support", "program"),
        ],
    );

    assert_eq!(check(&workspace), []);
}

#[test]
fn feature_of_a_shipped_crate_that_only_a_test_crate_turns_on_fails() {
    let contract = FeatureOf::new("program", "plan-contract");
    let mut workspace = workspace_with(&["support"], &[("program", "plan-contract")], Vec::new());
    workspace.feature_requests = vec![request("support", Kind::Normal, &contract)];

    assert_eq!(
        check(&workspace),
        [turned_on_only_for_tests(&contract, &["support"])]
    );
}

#[test]
fn feature_that_dev_dependencies_turn_on_fails_also_for_the_crate_itself() {
    let contract = FeatureOf::new("program", "plan-contract");
    let mut workspace = workspace_with(&[], &[("program", "plan-contract")], Vec::new());
    workspace.feature_requests = vec![
        request("program", Kind::Dev, &contract),
        request("worker", Kind::Dev, &contract),
    ];

    assert_eq!(
        check(&workspace),
        [turned_on_only_for_tests(&contract, &["program", "worker"])]
    );
}

#[test]
fn feature_that_a_shipped_crate_also_turns_on_passes() {
    let alloc = FeatureOf::new("program", "alloc");
    let mut workspace = workspace_with(&["support"], &[("program", "alloc")], Vec::new());
    workspace.feature_requests = vec![
        request("support", Kind::Normal, &alloc),
        request("worker", Kind::Dev, &alloc),
        request("worker", Kind::Build, &alloc),
    ];

    assert_eq!(check(&workspace), []);
}

#[test]
fn feature_turned_on_through_a_feature_that_only_tests_turn_on_fails_with_that_feature() {
    let checked = FeatureOf::new("worker", "checked");
    let contract = FeatureOf::new("program", "plan-contract");
    let mut workspace = workspace_with(
        &["support"],
        &[("worker", "checked"), ("program", "plan-contract")],
        Vec::new(),
    );
    turns_on(&mut workspace, &checked, &contract);
    workspace.feature_requests = vec![request("support", Kind::Normal, &checked)];

    assert_eq!(
        check(&workspace),
        [
            turned_on_only_for_tests(&contract, &["support"]),
            turned_on_only_for_tests(&checked, &["support"]),
        ]
    );
}

#[test]
fn feature_of_a_test_crate_that_turns_on_a_feature_of_a_shipped_crate_fails() {
    let fake = FeatureOf::new("support", "fake");
    let contract = FeatureOf::new("program", "plan-contract");
    let mut workspace = workspace_with(
        &["support"],
        &[("support", "fake"), ("program", "plan-contract")],
        Vec::new(),
    );
    turns_on(&mut workspace, &fake, &contract);

    assert_eq!(
        check(&workspace),
        [turned_on_only_for_tests(&contract, &["support"])]
    );
}

#[test]
fn features_that_the_default_of_a_shipped_crate_turns_on_pass() {
    let default = FeatureOf::new("program", DEFAULT_FEATURE);
    let contract = FeatureOf::new("program", "plan-contract");
    let mut workspace = workspace_with(
        &["support"],
        &[("program", DEFAULT_FEATURE), ("program", "plan-contract")],
        Vec::new(),
    );
    turns_on(&mut workspace, &default, &contract);
    workspace.feature_requests = vec![request("support", Kind::Normal, &contract)];

    assert_eq!(check(&workspace), []);
}

#[test]
fn shipped_crate_may_not_have_the_test_feature_even_unused_and_a_test_crate_may() {
    let workspace = workspace_with(
        &["support"],
        &[
            ("program", "testing"),
            ("support", "testing"),
            ("worker", "alloc"),
        ],
        Vec::new(),
    );

    assert_eq!(
        check(&workspace),
        [RoleProblem::TestFeatureShipped {
            feature: FeatureOf::new("program", "testing"),
            evidence: TestFeatureEvidence::NamedForTests,
        }]
    );
}

#[test]
fn workspace_without_test_crates_and_features_passes() {
    let workspace = Workspace {
        crates: BTreeMap::new(),
        ..workspace_with(&[], &[], vec![depends("program", "worker")])
    };

    assert_eq!(check(&workspace), []);
}
