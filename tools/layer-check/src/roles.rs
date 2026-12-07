// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};

use crate::metadata::{DEFAULT_FEATURE, FeatureOf, FeatureRequest, Kind, Role, Workspace};

#[cfg(test)]
mod tests;

const TEST_FEATURE: &str = "testing";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RoleProblem {
    TestCrateShipped {
        dependent: String,
        dependency: String,
        kinds: BTreeSet<Kind>,
    },
    TestFeatureShipped {
        feature: FeatureOf,
        evidence: TestFeatureEvidence,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TestFeatureEvidence {
    NamedForTests,
    TurnedOnOnlyForTests { turned_on_by: BTreeSet<String> },
}

pub(crate) fn check(workspace: &Workspace) -> Vec<RoleProblem> {
    shipped_test_crates(workspace)
        .chain(shipped_test_features(workspace))
        .collect()
}

fn role_of(workspace: &Workspace, name: &str) -> Option<Role> {
    workspace.crates.get(name).map(|member| member.role)
}

fn shipped_test_crates(workspace: &Workspace) -> impl Iterator<Item = RoleProblem> {
    workspace.edges.iter().filter_map(|edge| {
        let kinds: BTreeSet<Kind> = (edge.kinds.iter().copied())
            .filter(|&kind| kind != Kind::Dev)
            .collect();
        let ships_a_test_crate = role_of(workspace, &edge.dependent) == Some(Role::Shipped)
            && role_of(workspace, &edge.dependency) == Some(Role::Test)
            && !kinds.is_empty();
        ships_a_test_crate.then(|| RoleProblem::TestCrateShipped {
            dependent: edge.dependent.clone(),
            dependency: edge.dependency.clone(),
            kinds,
        })
    })
}

fn shipped_test_features(workspace: &Workspace) -> impl Iterator<Item = RoleProblem> {
    let shipped = turned_on_through(workspace, shipped_roots(workspace));
    let mut turned_on_by: BTreeMap<FeatureOf, BTreeSet<String>> = BTreeMap::new();
    for (test, root) in test_roots(workspace) {
        for feature in turned_on_through(workspace, [root]) {
            turned_on_by
                .entry(feature)
                .or_default()
                .extend([test.clone()]);
        }
    }
    shipped_features(workspace).filter_map(move |feature| {
        let evidence = match turned_on_by.get(&feature) {
            Some(tests) if !shipped.contains(&feature) => {
                TestFeatureEvidence::TurnedOnOnlyForTests {
                    turned_on_by: tests.clone(),
                }
            }
            _ if feature.feature == TEST_FEATURE => TestFeatureEvidence::NamedForTests,
            _ => return None,
        };
        Some(RoleProblem::TestFeatureShipped { feature, evidence })
    })
}

fn shipped_features(workspace: &Workspace) -> impl Iterator<Item = FeatureOf> {
    (workspace.crates.iter())
        .filter(|(_, member)| member.role == Role::Shipped)
        .flat_map(|(name, member)| {
            (member.features.keys()).map(|feature| FeatureOf::new(name, feature))
        })
}

fn ships(workspace: &Workspace, request: &FeatureRequest) -> bool {
    request.kind != Kind::Dev && role_of(workspace, &request.dependent) == Some(Role::Shipped)
}

fn shipped_roots(workspace: &Workspace) -> Vec<FeatureOf> {
    let requested = (workspace.feature_requests.iter())
        .filter(|request| ships(workspace, request))
        .flat_map(|request| request.features.iter().cloned());
    let defaults = shipped_features(workspace).filter(|feature| feature.feature == DEFAULT_FEATURE);
    requested.chain(defaults).collect()
}

fn test_roots(workspace: &Workspace) -> Vec<(String, FeatureOf)> {
    let requested = (workspace.feature_requests.iter())
        .filter(|request| !ships(workspace, request))
        .flat_map(|request| {
            (request.features.iter()).map(|feature| (request.dependent.clone(), feature.clone()))
        });
    let of_test_crates = (workspace.crates.iter())
        .filter(|(_, member)| member.role == Role::Test)
        .flat_map(|(name, member)| {
            (member.features.keys()).map(|feature| (name.clone(), FeatureOf::new(name, feature)))
        });
    requested.chain(of_test_crates).collect()
}

fn turned_on_through(
    workspace: &Workspace,
    roots: impl IntoIterator<Item = FeatureOf>,
) -> BTreeSet<FeatureOf> {
    let mut turned_on = BTreeSet::new();
    let mut pending: Vec<FeatureOf> = roots.into_iter().collect();
    while let Some(feature) = pending.pop() {
        let entries = (workspace.crates.get(&feature.crate_name))
            .and_then(|member| member.features.get(&feature.feature));
        if let Some(entries) = entries
            && turned_on.insert(feature)
        {
            pending.extend(entries.iter().cloned());
        }
    }
    turned_on
}
