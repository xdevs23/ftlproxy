// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use crate::metadata::Workspace;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PathEntryProblem {
    Missing {
        crate_name: String,
    },
    Elsewhere {
        crate_name: String,
        entry: PathBuf,
        directory: PathBuf,
    },
}

pub(crate) fn check(workspace: &Workspace) -> Vec<PathEntryProblem> {
    workspace
        .crates
        .iter()
        .filter_map(|(name, member)| match workspace.path_entries.get(name) {
            None => Some(PathEntryProblem::Missing {
                crate_name: name.clone(),
            }),
            Some(entry) if *entry != member.directory => Some(PathEntryProblem::Elsewhere {
                crate_name: name.clone(),
                entry: entry.clone(),
                directory: member.directory.clone(),
            }),
            Some(_) => None,
        })
        .collect()
}
