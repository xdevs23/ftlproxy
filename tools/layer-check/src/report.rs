// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::Display;
use std::path::Path;

use crate::metadata::FeatureOf;
use crate::path_entries::PathEntryProblem;
use crate::roles::{RoleProblem, TestFeatureEvidence};
use crate::rules::{Cause, Problem, RuleResult, Verdict, Violation};
use crate::sources::{Findings, MissingRegistration};
use crate::unsafe_code::MissingForbid;
use crate::vendor_names::{FoundIn, VendorMention};

#[cfg(test)]
mod tests;

pub(crate) fn describe(verdict: &Verdict, layer_file: &Path) -> Vec<String> {
    let layer_file = layer_file.display();
    let problems = verdict
        .problems
        .iter()
        .map(|problem| describe_problem(problem, &layer_file));
    let rules = verdict.results.iter().flat_map(|result| {
        std::iter::once(describe_rule(result))
            .chain(result.violations.iter().map(describe_violation))
    });
    problems.chain(rules).collect()
}

pub(crate) fn describe_path_entries(problems: &[PathEntryProblem]) -> Vec<String> {
    problems.iter().map(describe_path_entry).collect()
}

pub(crate) fn describe_sources(findings: &Findings, layer_file: &Path) -> Vec<String> {
    let layer_file = layer_file.display();
    let missing_forbids = findings.missing_forbids.iter().map(describe_missing_forbid);
    let vendor_mentions = findings
        .vendor_mentions
        .iter()
        .map(|mention| describe_vendor_mention(mention, &layer_file));
    let missing_directories = findings
        .missing_directories
        .iter()
        .map(|directory| describe_missing_directory(directory, &layer_file));
    let missing_registrations = findings
        .missing_registrations
        .iter()
        .map(describe_missing_registration);
    missing_forbids
        .chain(vendor_mentions)
        .chain(missing_directories)
        .chain(missing_registrations)
        .collect()
}

pub(crate) fn describe_roles(problems: &[RoleProblem]) -> Vec<String> {
    problems.iter().map(describe_role_problem).collect()
}

pub(crate) fn describe_failure(layer_file: &Path) -> String {
    format!(
        "The layer check failed. Remove each dependency that breaks a rule, or correct the layer \
         or the vendor of its crate in {}. A line about a crate, a vendor, a path entry, a crate \
         root or a vendor name ends with its fix.",
        layer_file.display()
    )
}

fn describe_problem(problem: &Problem, layer_file: &impl Display) -> String {
    match problem {
        Problem::NoLayer(name) => {
            format!(
                "{name} has no layer. Add it to [layers], to the order of the rule of foundation or \
             to a vendor in [vendors] in {layer_file}."
            )
        }
        Problem::NoCrate(name) => format!(
            "{layer_file} lists {name}, which is not a crate of the workspace. Remove the entry."
        ),
        Problem::VendorNotListed {
            vendor,
            listing_crate,
        } => format!(
            "[vendors] in {layer_file} lists {vendor}, and {listing_crate} depends on none of its \
             crates. Add the crate of {vendor} that registers it to the dependencies of \
             {listing_crate}, or remove {vendor} from [vendors]."
        ),
    }
}

fn describe_path_entry(problem: &PathEntryProblem) -> String {
    match problem {
        PathEntryProblem::Missing { crate_name } => format!(
            "{crate_name} has no path entry in [workspace.dependencies] in Cargo.toml. Add one with \
             the path of the directory of the crate."
        ),
        PathEntryProblem::Elsewhere {
            crate_name,
            entry,
            directory,
        } => format!(
            "The entry of {crate_name} in [workspace.dependencies] in Cargo.toml has the path {}, \
             and the crate is in {}. Change the path to the directory of the crate.",
            entry.display(),
            directory.display()
        ),
    }
}

fn describe_rule(result: &RuleResult) -> String {
    let allowed = sorted_names(result.may_depend_on.iter());
    format!(
        "rule {} (depends on {allowed} only): violating edges: {}",
        result.layer,
        result.violations.len()
    )
}

fn describe_violation(violation: &Violation) -> String {
    let edge = &violation.edge;
    let kinds = sorted_names(edge.kinds.iter());
    let cause = match violation.cause {
        Cause::LayerNotAllowed => "",
        Cause::LaterInOrder => ", which comes later in the order of the layer",
        Cause::OtherVendor => ", which belongs to another vendor",
    };
    format!(
        "  {} ({}) -> {} ({}) [{kinds}]{cause}",
        edge.dependent, violation.dependent_layer, edge.dependency, violation.dependency_layer
    )
}

fn describe_missing_forbid(missing: &MissingForbid) -> String {
    format!(
        "The root {} of {} has no unsafe code in its module tree and does not forbid it. Add \
         `#![forbid(unsafe_code)]` to the file.",
        missing.root.display(),
        missing.crate_name
    )
}

fn describe_vendor_mention(mention: &VendorMention, layer_file: &impl Display) -> String {
    let path = mention.path.display();
    let line = mention.line;
    let vendor = &mention.vendor;
    match &mention.found_in {
        FoundIn::Crate { name, layer } => format!(
            "{path}:{line}: {name} ({layer}) names the vendor {vendor}. Remove the name, since the \
             crates of the layer {layer} have no driver knowledge."
        ),
        FoundIn::Directory(directory) => format!(
            "{path}:{line}: the directory {} names the vendor {vendor}. Remove the name, since \
             [sources_without_vendor] in {layer_file} lists the directory.",
            directory.display()
        ),
    }
}

fn describe_missing_directory(directory: &Path, layer_file: &impl Display) -> String {
    format!(
        "[sources_without_vendor] in {layer_file} lists the directory {}, which does not exist. \
         Correct the path, or remove the entry.",
        directory.display()
    )
}

fn describe_missing_registration(missing: &MissingRegistration) -> String {
    format!(
        "{} registers {}, which has no register module {}. Add the module with the types that \
         {} registers, or remove the dependency.",
        missing.listing_crate,
        missing.crate_name,
        missing.path.display(),
        missing.listing_crate
    )
}

fn describe_role_problem(problem: &RoleProblem) -> String {
    match problem {
        RoleProblem::TestCrateShipped {
            dependent,
            dependency,
            kinds,
        } => format!(
            "{dependent} ships the test crate {dependency} [{}]. List {dependency} only under \
             [dev-dependencies] of {dependent}.",
            sorted_names(kinds.iter())
        ),
        RoleProblem::TestFeatureShipped { feature, evidence } => {
            let FeatureOf {
                crate_name,
                feature,
            } = feature;
            let reason = match evidence {
                TestFeatureEvidence::NamedForTests => {
                    format!("has the feature {feature}, the name of a feature for tests")
                }
                TestFeatureEvidence::TurnedOnOnlyForTests { turned_on_by } => format!(
                    "has the feature {feature}, which only test crates and [dev-dependencies] \
                     turn on [{}]",
                    sorted_names(turned_on_by.iter())
                ),
            };
            format!(
                "{crate_name} ships and {reason}. Move the code of the feature into a crate with \
                 role = \"test\" in [package.metadata.ftlproxy], and list that crate under \
                 [dev-dependencies]."
            )
        }
    }
}

fn sorted_names<T: Display>(items: impl Iterator<Item = T>) -> String {
    let mut names: Vec<String> = items.map(|item| item.to_string()).collect();
    names.sort_unstable();
    names.join(", ")
}
