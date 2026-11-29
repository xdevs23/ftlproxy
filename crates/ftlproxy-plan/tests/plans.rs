// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use ftlproxy_plan::{Argument, Plan};
use serde::Deserialize;

#[derive(Deserialize)]
struct Declared {
    #[serde(default)]
    parameters: toml::Table,
}

#[test]
fn every_plan_parses() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/plans");
    let mut parsed = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "toml") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let declared: Declared = toml::from_str(&text).unwrap();
        let arguments: Vec<Argument> = (declared.parameters.into_iter())
            .map(|(name, _kind)| Argument {
                name,
                value: "1".to_owned(),
            })
            .collect();
        if let Err(error) = Plan::parse_with(&text, &arguments) {
            panic!("{}: {error}", path.display());
        }
        parsed += 1;
    }
    assert!(parsed > 0, "{} does not contain a plan", dir.display());
}
