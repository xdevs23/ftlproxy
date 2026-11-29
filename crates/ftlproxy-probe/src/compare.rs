// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::str::FromStr;

use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_host_driver::sweep::{JsonPointer, SweepReport};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::decode::Decoded;

pub(crate) fn differences(left: &Value, right: &Value) -> Map<String, Value> {
    let mut differences = Map::new();
    walk(left, right, &JsonPointer::default(), &mut differences);
    differences
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Comparison {
    pub differing: Map<String, Value>,
    pub allowed: Map<String, Value>,
}

impl Comparison {
    pub(crate) fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a comparison is JSON")
    }
}

pub(crate) fn split_allowed(
    differences: Map<String, Value>,
    allows: impl Fn(&str) -> bool,
) -> Comparison {
    let (allowed, differing) = differences
        .into_iter()
        .partition(|(pointer, _)| allows(pointer));
    Comparison { differing, allowed }
}

#[derive(Clone, Debug)]
pub(crate) struct PointerPattern(Regex);

impl PointerPattern {
    pub(crate) fn matches(&self, pointer: &str) -> bool {
        self.0.is_match(pointer)
    }
}

impl FromStr for PointerPattern {
    type Err = regex::Error;

    fn from_str(pattern: &str) -> Result<Self, regex::Error> {
        Regex::new(&format!("^(?:{pattern})$")).map(PointerPattern)
    }
}

#[derive(Debug)]
pub(crate) enum GuestRewritesError {
    NotQueriesOutput(serde_json::Error),
    Unserved(UnservedDriver),
    NotVendorReport(serde_json::Error),
}

impl fmt::Display for GuestRewritesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestRewritesError::NotQueriesOutput(_) => {
                f.write_str("the document is not an output of queries")
            }
            GuestRewritesError::Unserved(_) => f.write_str(
                "the vendors do not support the DRM driver of the device in the document",
            ),
            GuestRewritesError::NotVendorReport(_) => {
                f.write_str("the report under /queries is not a report of the vendor of the device")
            }
        }
    }
}

impl Error for GuestRewritesError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            GuestRewritesError::NotQueriesOutput(source)
            | GuestRewritesError::NotVendorReport(source) => Some(source),
            GuestRewritesError::Unserved(source) => Some(source),
        }
    }
}

pub(crate) fn guest_rewrites(document: &Value) -> Result<BTreeSet<String>, GuestRewritesError> {
    let decoded = Decoded::deserialize(document).map_err(GuestRewritesError::NotQueriesOutput)?;
    let vendor = decoded
        .identity
        .vendor()
        .map_err(GuestRewritesError::Unserved)?;
    rewritten_pointers(&decoded, &vendor).map_err(GuestRewritesError::NotVendorReport)
}

fn rewritten_pointers(
    decoded: &Decoded,
    reporter: &dyn SweepReport,
) -> Result<BTreeSet<String>, serde_json::Error> {
    let queries = JsonPointer::default().child("queries");
    let rewritten = reporter.guest_rewritten(&decoded.queries)?;
    Ok(rewritten
        .iter()
        .map(|pointer| pointer.under(&queries).to_string())
        .collect())
}

fn walk(left: &Value, right: &Value, path: &JsonPointer, differences: &mut Map<String, Value>) {
    match (left, right) {
        (Value::Object(left_fields), Value::Object(right_fields)) => {
            let keys = left_fields.keys().chain(
                right_fields
                    .keys()
                    .filter(|key| !left_fields.contains_key(*key)),
            );
            for key in keys {
                let side =
                    |fields: &Map<String, Value>| fields.get(key).cloned().unwrap_or(Value::Null);
                walk(
                    &side(left_fields),
                    &side(right_fields),
                    &path.child(key),
                    differences,
                );
            }
        }
        (Value::Array(left_items), Value::Array(right_items))
            if left_items.len() == right_items.len() =>
        {
            for (index, (left, right)) in left_items.iter().zip(right_items).enumerate() {
                walk(left, right, &path.child(index), differences);
            }
        }
        _ if left != right => {
            let _none_for_a_new_path = differences.insert(path.to_string(), json!([left, right]));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::StandIn;

    #[test]
    fn differences_are_named_by_their_pointers() {
        let left = json!({ "a": { "b/c": 1, "d": [1, 2] }, "e": [1], "f": 0 });
        let right = json!({ "a": { "b/c": 2, "d": [1, 3] }, "e": [1, 2], "g": 0 });
        assert_eq!(
            Value::Object(differences(&left, &right)),
            json!({
                "/a/b~1c": [1, 2],
                "/a/d/1": [2, 3],
                "/e": [[1], [1, 2]],
                "/f": [0, null],
                "/g": [null, 0],
            })
        );
        assert!(differences(&left, &left).is_empty());
    }

    #[test]
    fn allowed_differences_match_whole_pointers() {
        let left = json!({ "regions": [{ "total": 1, "used": 2 }, { "total": 3, "used": 4 }] });
        let right = json!({ "regions": [{ "total": 5, "used": 6 }, { "total": 7, "used": 4 }] });
        let allow: [PointerPattern; 2] = [
            "/regions/0/(total|used)".parse().unwrap(),
            "total".parse().unwrap(),
        ];
        let comparison = split_allowed(differences(&left, &right), |pointer| {
            allow.iter().any(|pattern| pattern.matches(pointer))
        });
        assert_eq!(
            comparison,
            Comparison {
                differing: [("/regions/1/total".into(), json!([3, 7]))]
                    .into_iter()
                    .collect(),
                allowed: [
                    ("/regions/0/total".into(), json!([1, 5])),
                    ("/regions/0/used".into(), json!([2, 6])),
                ]
                .into_iter()
                .collect(),
            }
        );
    }

    #[test]
    fn the_pointers_of_the_reporter_lie_under_queries() {
        let document = json!({
            "identity": {
                "pci": {
                    "vendor": "1234",
                    "device": "abcd",
                    "revision": "00",
                    "class": "030000",
                    "subsystem_vendor": "0000",
                    "subsystem_device": "0000",
                },
                "drm": { "name": "stand-in", "version": "1.1.0", "date": "0", "desc": "a device" },
            },
            "queries": { "A": 1, "B": 2 },
        });
        let decoded = Decoded::deserialize(&document).unwrap();
        let pointers: Vec<String> = rewritten_pointers(&decoded, &StandIn)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(pointers, ["/queries/A", "/queries/B"]);
        let unserved = guest_rewrites(&document).unwrap_err();
        let drm_name = b"stand-in".to_vec();
        assert!(
            matches!(&unserved, GuestRewritesError::Unserved(unserved) if *unserved == UnservedDriver { drm_name }),
            "{unserved:?}"
        );
    }
}
