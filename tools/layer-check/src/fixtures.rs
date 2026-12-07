// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{env, fs, process};

use crate::layers::{FoundationRule, Layer, Layers, ListedDirectory, Rule, Rules};
use crate::metadata::{Crate, Edge, Kind, Role, Workspace};

const LISTED: [(&str, Layer); 3] = [
    ("worker", Layer::Worker),
    ("program", Layer::Wiring),
    ("first-test", Layer::Wiring),
];

const FOUNDATION: [&str; 2] = ["early", "late"];

const VENDOR_CRATES: [&str; 3] = ["driver", "driver-uapi", "other-driver"];

const LISTING_CRATE: &str = "program";

pub(crate) fn listed() -> BTreeMap<String, Layer> {
    LISTED
        .into_iter()
        .map(|(name, layer)| (name.to_owned(), layer))
        .collect()
}

pub(crate) fn vendors() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([
        ("first".to_owned(), names(&["driver-uapi", "driver"])),
        ("second".to_owned(), names(&["other-driver"])),
    ])
}

pub(crate) fn serves() -> BTreeMap<String, String> {
    BTreeMap::from([("first-test".to_owned(), "first".to_owned())])
}

pub(crate) fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

pub(crate) fn rule(allowed: &[Layer]) -> Rule {
    Rule {
        may_depend_on: allowed.iter().copied().collect(),
    }
}

pub(crate) fn foundation_rule() -> FoundationRule {
    FoundationRule {
        may_depend_on: [Layer::Foundation].into(),
        order: names(&FOUNDATION),
    }
}

pub(crate) fn open_rules() -> Rules {
    let open = || rule(&Layer::ALL);
    Rules {
        foundation: FoundationRule {
            may_depend_on: Layer::ALL.into(),
            order: Vec::new(),
        },
        tools: open(),
        worker: open(),
        vendor: open(),
        wiring: open(),
    }
}

pub(crate) fn listing_crates() -> BTreeSet<String> {
    BTreeSet::from([LISTING_CRATE.to_owned()])
}

pub(crate) fn layers(rules: Rules) -> Layers {
    layers_with_directories(rules, Path::new(""), &[])
}

pub(crate) fn layers_with_directories(rules: Rules, root: &Path, directories: &[&str]) -> Layers {
    let directories = directories
        .iter()
        .map(|&listed| ListedDirectory {
            listed: listed.into(),
            path: root.join(listed),
        })
        .collect();
    Layers::new(
        listed(),
        rules,
        &vendors(),
        &serves(),
        listing_crates(),
        directories,
    )
    .expect("the fixtures are consistent")
}

pub(crate) fn layers_listing(crates: &[(&str, Layer)]) -> Layers {
    let listed = crates
        .iter()
        .map(|&(name, layer)| (name.to_owned(), layer))
        .collect();
    let listing_crate = crates.first().expect("a crate lists the vendors").0;
    Layers::new(
        listed,
        open_rules(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        BTreeSet::from([listing_crate.to_owned()]),
        BTreeSet::new(),
    )
    .expect("the layers are consistent")
}

pub(crate) fn workspace(edges: Vec<Edge>) -> Workspace {
    workspace_with(&[], edges.into_iter().chain(listing_edges()).collect())
}

pub(crate) fn workspace_without_vendor_list(edges: Vec<Edge>) -> Workspace {
    workspace_with(&[], edges)
}

pub(crate) fn foundation_workspace(edges: Vec<Edge>) -> Workspace {
    workspace_with(
        &FOUNDATION,
        edges.into_iter().chain(listing_edges()).collect(),
    )
}

fn listing_edges() -> [Edge; 2] {
    [
        depends(LISTING_CRATE, "driver"),
        depends(LISTING_CRATE, "other-driver"),
    ]
}

fn workspace_with(extra: &[&str], edges: Vec<Edge>) -> Workspace {
    let names: Vec<&str> = LISTED
        .into_iter()
        .map(|(name, _)| name)
        .chain(VENDOR_CRATES)
        .chain(extra.iter().copied())
        .collect();
    Workspace {
        edges,
        ..workspace_of(&names)
    }
}

pub(crate) fn workspace_of(crates: &[&str]) -> Workspace {
    let crates = crates_without_sources(crates);
    let path_entries = crates
        .iter()
        .map(|(name, member)| (name.clone(), member.directory.clone()))
        .collect();
    Workspace {
        crates,
        path_entries,
        edges: Vec::new(),
        feature_requests: Vec::new(),
    }
}

fn crates_without_sources(names: &[&str]) -> BTreeMap<String, Crate> {
    names
        .iter()
        .map(|&name| {
            let no_sources = Crate {
                directory: PathBuf::new(),
                roots: Vec::new(),
                role: Role::Shipped,
                features: BTreeMap::new(),
            };
            (name.to_owned(), no_sources)
        })
        .collect()
}

pub(crate) struct TestDirectory(PathBuf);

impl TestDirectory {
    pub(crate) fn with(test: &str, files: &[(&str, &str)]) -> TestDirectory {
        let path = env::temp_dir().join(format!("ftlproxy-layer-check-{}-{test}", process::id()));
        fs::create_dir(&path).expect("the directory of the test is new");
        let directory = TestDirectory(path);
        for (path, text) in files {
            let path = directory.0.join(path);
            fs::create_dir_all(path.parent().expect("the file is in a directory"))
                .expect("the directory is created");
            fs::write(path, text).expect("the file is written");
        }
        directory
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("{} is not removed: {error}", self.0.display());
        }
    }
}

pub(crate) fn depends(dependent: &str, dependency: &str) -> Edge {
    depends_as(dependent, dependency, &[Kind::Normal])
}

pub(crate) fn depends_as(dependent: &str, dependency: &str, kinds: &[Kind]) -> Edge {
    Edge {
        dependent: dependent.to_owned(),
        dependency: dependency.to_owned(),
        kinds: kinds.iter().copied().collect(),
    }
}
