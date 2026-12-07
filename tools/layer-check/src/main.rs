// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod layers;
mod metadata;
mod module_tree;
mod path_entries;
mod report;
mod roles;
mod rules;
mod sources;
mod unsafe_code;
mod vendor_names;

#[cfg(test)]
mod fixtures;

use std::env;
use std::fmt::Display;
use std::path::PathBuf;
use std::process::ExitCode;

use layers::Layers;
use metadata::Workspace;

const DEFAULT_LAYER_FILE: &str = "layers.toml";

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let layer_file = arguments
        .next()
        .map_or_else(|| PathBuf::from(DEFAULT_LAYER_FILE), PathBuf::from);
    if arguments.next().is_some() {
        return cannot_check(
            "Usage: ftlproxy-layer-check [layer file]. Give at most one argument, the path of the \
             layer file.",
        );
    }
    let layers = match Layers::read(&layer_file) {
        Ok(layers) => layers,
        Err(error) => return cannot_check(format_args!("{}: {error}", layer_file.display())),
    };
    let workspace = match Workspace::read() {
        Ok(workspace) => workspace,
        Err(error) => return cannot_check(error),
    };
    let findings = match sources::check(&workspace, &layers) {
        Ok(findings) => findings,
        Err(error) => return cannot_check(error),
    };
    let verdict = rules::check(&workspace, &layers);
    let path_entry_problems = path_entries::check(&workspace);
    let role_problems = roles::check(&workspace);
    for line in report::describe(&verdict, &layer_file)
        .into_iter()
        .chain(report::describe_path_entries(&path_entry_problems))
        .chain(report::describe_sources(&findings, &layer_file))
        .chain(report::describe_roles(&role_problems))
    {
        println!("{line}");
    }
    if verdict.failed()
        || !path_entry_problems.is_empty()
        || findings.failed()
        || !role_problems.is_empty()
    {
        eprintln!("{}", report::describe_failure(&layer_file));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn cannot_check(message: impl Display) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(2)
}
