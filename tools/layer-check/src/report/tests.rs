// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;

use super::*;
use crate::fixtures::{
    depends, depends_as, foundation_rule, foundation_workspace, layers, layers_listing, open_rules,
    rule, workspace, workspace_of, workspace_without_vendor_list,
};
use crate::layers::{Layer, Rules};
use crate::metadata::{Edge, Kind, Workspace};
use crate::path_entries::PathEntryProblem;
use crate::roles::RoleProblem;
use crate::rules::check;
use crate::sources::MissingRegistration;
use crate::unsafe_code::MissingForbid;
use crate::vendor_names::{FoundIn, VendorMention};

const LAYER_FILE: &str = "layers.toml";

fn report_on(rules: Rules, edges: Vec<Edge>) -> Vec<String> {
    report_on_workspace(&workspace(edges), rules)
}

fn report_on_workspace(workspace: &Workspace, rules: Rules) -> Vec<String> {
    describe(&check(workspace, &layers(rules)), Path::new(LAYER_FILE))
}

fn lines_of_rule<'a>(lines: &'a [String], layer: &str) -> Vec<&'a str> {
    let start = lines
        .iter()
        .position(|line| line.starts_with(&format!("rule {layer} ")))
        .expect("the report has the rule");
    let violations = lines[start + 1..]
        .iter()
        .take_while(|line| line.starts_with("  "));
    std::iter::once(&lines[start])
        .chain(violations)
        .map(String::as_str)
        .collect()
}

#[test]
fn report_has_a_line_for_the_rule_of_every_layer() {
    let lines = report_on(open_rules(), Vec::new());

    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("rule "))
            .count(),
        Layer::ALL.len()
    );
}

#[test]
fn violation_is_listed_with_its_kinds_in_alphabetical_order() {
    let edge = depends_as("worker", "driver", &[Kind::Normal, Kind::Dev]);

    let lines = report_on(
        Rules {
            worker: rule(&[Layer::Foundation, Layer::Worker]),
            ..open_rules()
        },
        vec![edge],
    );

    assert_eq!(
        lines_of_rule(&lines, "worker"),
        [
            "rule worker (depends on foundation, worker only): violating edges: 1",
            "  worker (worker) -> driver (vendor) [dev, normal]",
        ]
    );
}

#[test]
fn rule_that_is_not_broken_has_no_violating_edge() {
    let lines = report_on(
        Rules {
            worker: rule(&[Layer::Worker]),
            ..open_rules()
        },
        Vec::new(),
    );

    assert_eq!(
        lines_of_rule(&lines, "worker"),
        ["rule worker (depends on worker only): violating edges: 0"]
    );
}

#[test]
fn cause_of_a_violation_is_added_to_its_line() {
    let lines = report_on_workspace(
        &foundation_workspace(vec![
            depends("early", "late"),
            depends("driver", "other-driver"),
        ]),
        Rules {
            foundation: foundation_rule(),
            vendor: rule(&[Layer::Vendor]),
            ..open_rules()
        },
    );

    assert_eq!(
        lines_of_rule(&lines, "foundation"),
        [
            "rule foundation (depends on foundation only): violating edges: 1",
            "  early (foundation) -> late (foundation) [normal], which comes later in the order \
             of the layer",
        ]
    );
    assert_eq!(
        lines_of_rule(&lines, "vendor"),
        [
            "rule vendor (depends on vendor only): violating edges: 1",
            "  driver (vendor) -> other-driver (vendor) [normal], which belongs to another vendor",
        ]
    );
}

#[test]
fn crate_without_a_layer_and_entry_without_a_crate_name_their_fix() {
    let layers = layers_listing(&[("kept", Layer::Tools), ("gone", Layer::Tools)]);

    let lines = describe(
        &check(&workspace_of(&["kept", "new"]), &layers),
        Path::new(LAYER_FILE),
    );

    assert_eq!(
        lines[..2],
        [
            "new has no layer. Add it to [layers], to the order of the rule of foundation or to a \
             vendor in [vendors] in layers.toml.",
            "layers.toml lists gone, which is not a crate of the workspace. Remove the entry.",
        ]
    );
}

#[test]
fn vendor_that_the_crate_that_lists_the_vendors_leaves_out_names_its_fix() {
    let lines = report_on_workspace(
        &workspace_without_vendor_list(vec![depends("program", "driver")]),
        open_rules(),
    );

    assert_eq!(
        lines[0],
        "[vendors] in layers.toml lists second, and program depends on none of its crates. Add \
         the crate of second that registers it to the dependencies of program, or remove second \
         from [vendors]."
    );
}

#[test]
fn crate_whose_path_entry_is_missing_or_elsewhere_names_its_fix() {
    let problems = [
        PathEntryProblem::Missing {
            crate_name: "new".to_owned(),
        },
        PathEntryProblem::Elsewhere {
            crate_name: "moved".to_owned(),
            entry: "/w/crates/old".into(),
            directory: "/w/crates/moved".into(),
        },
    ];

    assert_eq!(
        describe_path_entries(&problems),
        [
            "new has no path entry in [workspace.dependencies] in Cargo.toml. Add one with the \
             path of the directory of the crate.",
            "The entry of moved in [workspace.dependencies] in Cargo.toml has the path \
             /w/crates/old, and the crate is in /w/crates/moved. Change the path to the directory \
             of the crate."
        ]
    );
}

#[test]
fn failure_names_the_layer_file_given_to_the_check() {
    let failure = describe_failure(Path::new("other-layers.toml"));

    assert!(failure.contains("the layer or the vendor of its crate in other-layers.toml"));
}

#[test]
fn root_without_a_forbid_line_with_a_vendor_name_and_missing_directory_name_their_fix() {
    let findings = Findings {
        missing_forbids: vec![MissingForbid {
            crate_name: "plain".to_owned(),
            root: "crates/plain/src/lib.rs".into(),
        }],
        vendor_mentions: vec![
            VendorMention {
                found_in: FoundIn::Crate {
                    name: "early".to_owned(),
                    layer: Layer::Foundation,
                },
                path: "crates/early/src/lib.rs".into(),
                line: 7,
                vendor: "first".to_owned(),
            },
            VendorMention {
                found_in: FoundIn::Directory("module/driver".into()),
                path: "module/driver/forward.rs".into(),
                line: 3,
                vendor: "first".to_owned(),
            },
        ],
        missing_directories: vec!["module/gone".into()],
        missing_registrations: vec![MissingRegistration {
            listing_crate: "program".to_owned(),
            crate_name: "driver".to_owned(),
            path: "crates/driver/src/register.rs".into(),
        }],
    };

    assert_eq!(
        describe_sources(&findings, Path::new("other-layers.toml")),
        [
            "The root crates/plain/src/lib.rs of plain has no unsafe code in its module tree and \
             does not forbid it. Add `#![forbid(unsafe_code)]` to the file.",
            "crates/early/src/lib.rs:7: early (foundation) names the vendor first. Remove the \
             name, since the crates of the layer foundation have no driver knowledge.",
            "module/driver/forward.rs:3: the directory module/driver names the vendor first. \
             Remove the name, since [sources_without_vendor] in other-layers.toml lists the \
             directory.",
            "[sources_without_vendor] in other-layers.toml lists the directory module/gone, which \
             does not exist. Correct the path, or remove the entry.",
            "program registers driver, which has no register module crates/driver/src/register.rs. \
             Add the module with the types that program registers, or remove the dependency.",
        ]
    );
}

#[test]
fn shipped_test_crate_and_shipped_test_feature_name_their_fix() {
    let problems = [
        RoleProblem::TestCrateShipped {
            dependent: "program".to_owned(),
            dependency: "support".to_owned(),
            kinds: [Kind::Normal, Kind::Build].into(),
        },
        RoleProblem::TestFeatureShipped {
            feature: FeatureOf::new("worker", "testing"),
            evidence: TestFeatureEvidence::NamedForTests,
        },
        RoleProblem::TestFeatureShipped {
            feature: FeatureOf::new("worker", "plan-contract"),
            evidence: TestFeatureEvidence::TurnedOnOnlyForTests {
                turned_on_by: ["support".to_owned(), "program".to_owned()].into(),
            },
        },
    ];

    assert_eq!(
        describe_roles(&problems),
        [
            "program ships the test crate support [build, normal]. List support only under \
             [dev-dependencies] of program.",
            "worker ships and has the feature testing, the name of a feature for tests. Move the \
             code of the feature into a crate with role = \"test\" in [package.metadata.ftlproxy], \
             and list that crate under [dev-dependencies].",
            "worker ships and has the feature plan-contract, which only test crates and \
             [dev-dependencies] turn on [program, support]. Move the code of the feature into a \
             crate with role = \"test\" in [package.metadata.ftlproxy], and list that crate under \
             [dev-dependencies].",
        ]
    );
}
