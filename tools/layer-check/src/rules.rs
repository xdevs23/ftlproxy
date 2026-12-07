// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeSet, HashSet};

use crate::layers::{Layer, Layers};
use crate::metadata::{Edge, Kind, Workspace};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    LayerNotAllowed,
    LaterInOrder,
    OtherVendor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    NoLayer(String),
    NoCrate(String),
    VendorNotListed {
        vendor: String,
        listing_crate: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Violation {
    pub(crate) edge: Edge,
    pub(crate) dependent_layer: Layer,
    pub(crate) dependency_layer: Layer,
    pub(crate) cause: Cause,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RuleResult {
    pub(crate) layer: Layer,
    pub(crate) may_depend_on: HashSet<Layer>,
    pub(crate) violations: Vec<Violation>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) problems: Vec<Problem>,
    pub(crate) results: Vec<RuleResult>,
}

impl Verdict {
    pub(crate) fn failed(&self) -> bool {
        !self.problems.is_empty()
            || self
                .results
                .iter()
                .any(|result| !result.violations.is_empty())
    }
}

pub(crate) fn check(workspace: &Workspace, layers: &Layers) -> Verdict {
    let listed: BTreeSet<&str> = layers.crates().collect();
    let problems = workspace
        .crates
        .keys()
        .filter(|name| !listed.contains(name.as_str()))
        .map(|name| Problem::NoLayer(name.clone()))
        .chain(
            listed
                .iter()
                .filter(|name| !workspace.crates.contains_key(**name))
                .map(|name| Problem::NoCrate((*name).to_owned())),
        )
        .chain(vendors_not_listed(workspace, layers))
        .collect();
    let results = Layer::ALL
        .into_iter()
        .map(|layer| RuleResult {
            layer,
            may_depend_on: layers.rules().may_depend_on(layer).clone(),
            violations: violations(workspace, layers, layer),
        })
        .collect();
    Verdict { problems, results }
}

fn vendors_not_listed(workspace: &Workspace, layers: &Layers) -> Vec<Problem> {
    layers
        .listing_crates()
        .flat_map(|listing_crate| {
            let listed: BTreeSet<&str> = workspace
                .edges
                .iter()
                .filter(|edge| {
                    edge.dependent == listing_crate && edge.kinds.contains(&Kind::Normal)
                })
                .filter_map(|edge| layers.vendor_of(&edge.dependency))
                .collect();
            layers
                .vendors()
                .difference(&listed)
                .map(|vendor| Problem::VendorNotListed {
                    vendor: (*vendor).to_owned(),
                    listing_crate: listing_crate.to_owned(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn violations(workspace: &Workspace, layers: &Layers, layer: Layer) -> Vec<Violation> {
    workspace
        .edges
        .iter()
        .filter(|edge| layers.layer_of(&edge.dependent) == Some(layer))
        .filter_map(|edge| {
            let dependency_layer = layers.layer_of(&edge.dependency)?;
            let cause = rule_cause(layers, layer, edge, dependency_layer)
                .or_else(|| vendor_cause(layers, edge))?;
            Some(Violation {
                edge: edge.clone(),
                dependent_layer: layer,
                dependency_layer,
                cause,
            })
        })
        .collect()
}

fn rule_cause(
    layers: &Layers,
    layer: Layer,
    edge: &Edge,
    dependency_layer: Layer,
) -> Option<Cause> {
    let rules = layers.rules();
    if !rules.may_depend_on(layer).contains(&dependency_layer) {
        return Some(Cause::LayerNotAllowed);
    }
    let order = &rules.foundation.order;
    let position = |name: &String| order.iter().position(|listed| listed == name);
    match (position(&edge.dependency), position(&edge.dependent)) {
        (Some(dependency), Some(dependent)) if dependency >= dependent => Some(Cause::LaterInOrder),
        _ => None,
    }
}

fn vendor_cause(layers: &Layers, edge: &Edge) -> Option<Cause> {
    let dependent_vendor = layers.vendor_of(&edge.dependent)?;
    let dependency_vendor = layers.vendor_of(&edge.dependency)?;
    (dependent_vendor != dependency_vendor).then_some(Cause::OtherVendor)
}
