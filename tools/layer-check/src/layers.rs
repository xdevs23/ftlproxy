// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::{fmt, fs, io};

use serde::Deserialize;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) enum Layer {
    Foundation,
    Tools,
    Worker,
    Vendor,
    Wiring,
}

impl Layer {
    pub(crate) const ALL: [Self; 5] = [
        Self::Foundation,
        Self::Tools,
        Self::Worker,
        Self::Vendor,
        Self::Wiring,
    ];

    pub(crate) fn names_no_vendor(self) -> bool {
        matches!(self, Self::Foundation | Self::Tools | Self::Worker)
    }
}

impl fmt::Display for Layer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Foundation => "foundation",
            Self::Tools => "tools",
            Self::Worker => "worker",
            Self::Vendor => "vendor",
            Self::Wiring => "wiring",
        })
    }
}

impl FromStr for Layer {
    type Err = UnknownLayer;

    fn from_str(text: &str) -> Result<Self, UnknownLayer> {
        Self::ALL
            .into_iter()
            .find(|layer| layer.to_string() == text)
            .ok_or_else(|| UnknownLayer(text.to_owned()))
    }
}

impl TryFrom<String> for Layer {
    type Error = UnknownLayer;

    fn try_from(text: String) -> Result<Self, UnknownLayer> {
        text.parse()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnknownLayer(String);

impl fmt::Display for UnknownLayer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let layers = Layer::ALL.map(|layer| layer.to_string()).join(", ");
        write!(
            formatter,
            "{} is not a layer. Write one of the layers: {layers}.",
            self.0
        )
    }
}

impl StdError for UnknownLayer {}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub(crate) may_depend_on: HashSet<Layer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FoundationRule {
    pub(crate) may_depend_on: HashSet<Layer>,
    pub(crate) order: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rules {
    pub(crate) foundation: FoundationRule,
    pub(crate) tools: Rule,
    pub(crate) worker: Rule,
    pub(crate) vendor: Rule,
    pub(crate) wiring: Rule,
}

impl Rules {
    pub(crate) fn may_depend_on(&self, layer: Layer) -> &HashSet<Layer> {
        match layer {
            Layer::Foundation => &self.foundation.may_depend_on,
            Layer::Tools => &self.tools.may_depend_on,
            Layer::Worker => &self.worker.may_depend_on,
            Layer::Vendor => &self.vendor.may_depend_on,
            Layer::Wiring => &self.wiring.may_depend_on,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    layers: BTreeMap<String, Layer>,
    rules: Rules,
    vendors: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    serves: BTreeMap<String, String>,
    vendors_listed_by: BTreeSet<String>,
    #[serde(default)]
    sources_without_vendor: SourcesWithoutVendor,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcesWithoutVendor {
    directories: BTreeSet<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ListedDirectory {
    pub(crate) listed: PathBuf,
    pub(crate) path: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Layers {
    of_crate: BTreeMap<String, Layer>,
    rules: Rules,
    vendor_of: HashMap<String, String>,
    listing_crates: BTreeSet<String>,
    directories_without_vendor: BTreeSet<ListedDirectory>,
}

impl Layers {
    pub(crate) fn read(path: &Path) -> Result<Self, Error> {
        let text = fs::read_to_string(path).map_err(Error::Read)?;
        Self::parse(&text, path.parent().unwrap_or(Path::new("")))
    }

    fn parse(text: &str, root: &Path) -> Result<Self, Error> {
        let document: Document = toml::from_str(text).map_err(Error::Parse)?;
        let directories = document
            .sources_without_vendor
            .directories
            .into_iter()
            .map(|listed| ListedDirectory {
                path: root.join(&listed),
                listed,
            })
            .collect();
        Self::new(
            document.layers,
            document.rules,
            &document.vendors,
            &document.serves,
            document.vendors_listed_by,
            directories,
        )
    }

    pub(crate) fn new(
        listed: BTreeMap<String, Layer>,
        rules: Rules,
        vendors: &BTreeMap<String, Vec<String>>,
        serves: &BTreeMap<String, String>,
        listing_crates: BTreeSet<String>,
        directories_without_vendor: BTreeSet<ListedDirectory>,
    ) -> Result<Self, Error> {
        check_vendors(vendors)?;
        check_serving_crates(serves, &listed, vendors)?;
        let of_crate = assign_layers(listed, &rules, vendors)?;
        check_listing_crates(&listing_crates, &of_crate)?;
        let vendor_of = map_crates_to_vendors(vendors, serves);
        Ok(Self {
            of_crate,
            rules,
            vendor_of,
            listing_crates,
            directories_without_vendor,
        })
    }

    pub(crate) fn crates(&self) -> impl Iterator<Item = &str> {
        self.of_crate.keys().map(String::as_str)
    }

    pub(crate) fn layer_of(&self, name: &str) -> Option<Layer> {
        self.of_crate.get(name).copied()
    }

    pub(crate) fn rules(&self) -> &Rules {
        &self.rules
    }

    pub(crate) fn vendor_of(&self, name: &str) -> Option<&str> {
        self.vendor_of.get(name).map(String::as_str)
    }

    pub(crate) fn vendors(&self) -> BTreeSet<&str> {
        self.vendor_of.values().map(String::as_str).collect()
    }

    pub(crate) fn listing_crates(&self) -> impl Iterator<Item = &str> {
        self.listing_crates.iter().map(String::as_str)
    }

    pub(crate) fn directories_without_vendor(&self) -> &BTreeSet<ListedDirectory> {
        &self.directories_without_vendor
    }
}

fn is_defined_elsewhere(layer: Layer) -> bool {
    matches!(layer, Layer::Foundation | Layer::Vendor)
}

fn check_vendors(vendors: &BTreeMap<String, Vec<String>>) -> Result<(), Error> {
    for (vendor, names) in vendors {
        if names.is_empty() {
            return Err(Error::EmptyVendor {
                vendor: vendor.clone(),
            });
        }
    }
    Ok(())
}

fn check_listing_crates(
    listing_crates: &BTreeSet<String>,
    of_crate: &BTreeMap<String, Layer>,
) -> Result<(), Error> {
    if listing_crates.is_empty() {
        return Err(Error::NoListingCrate);
    }
    match listing_crates
        .iter()
        .find(|name| !of_crate.contains_key(*name))
    {
        Some(name) => Err(Error::ListingCrateWithoutLayer { name: name.clone() }),
        None => Ok(()),
    }
}

fn check_serving_crates(
    serves: &BTreeMap<String, String>,
    listed: &BTreeMap<String, Layer>,
    vendors: &BTreeMap<String, Vec<String>>,
) -> Result<(), Error> {
    for (name, vendor) in serves {
        if !listed.contains_key(name) {
            return Err(Error::ServingCrateNotInLayers { name: name.clone() });
        }
        if !vendors.contains_key(vendor) {
            return Err(Error::ServedVendorUnknown {
                name: name.clone(),
                vendor: vendor.clone(),
            });
        }
    }
    Ok(())
}

fn assign_layers(
    listed: BTreeMap<String, Layer>,
    rules: &Rules,
    vendors: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, Layer>, Error> {
    if let Some((name, &layer)) = listed
        .iter()
        .find(|&(_, &layer)| is_defined_elsewhere(layer))
    {
        return Err(Error::LayerDefinedElsewhere {
            name: name.clone(),
            layer,
        });
    }
    let foundation = (rules.foundation.order.iter()).map(|name| (name, Layer::Foundation));
    let vendor = vendors.values().flatten().map(|name| (name, Layer::Vendor));
    let mut of_crate = listed;
    for (name, layer) in foundation.chain(vendor) {
        if of_crate.insert(name.clone(), layer).is_some() {
            return Err(Error::ListedTwice { name: name.clone() });
        }
    }
    Ok(of_crate)
}

fn map_crates_to_vendors(
    vendors: &BTreeMap<String, Vec<String>>,
    serves: &BTreeMap<String, String>,
) -> HashMap<String, String> {
    let vendor_crates = (vendors.iter())
        .flat_map(|(vendor, names)| names.iter().map(move |name| (name.clone(), vendor.clone())));
    vendor_crates.chain(serves.clone()).collect()
}

#[derive(Debug)]
pub(crate) enum Error {
    Read(io::Error),
    Parse(toml::de::Error),
    EmptyVendor { vendor: String },
    LayerDefinedElsewhere { name: String, layer: Layer },
    ListedTwice { name: String },
    ServingCrateNotInLayers { name: String },
    ServedVendorUnknown { name: String, vendor: String },
    NoListingCrate,
    ListingCrateWithoutLayer { name: String },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(source) => write!(
                formatter,
                "The file cannot be read: {source}. Run the check in the root directory of the \
                 repository, or give the path of the file as the argument."
            ),
            Self::Parse(source) => write!(
                formatter,
                "The file does not describe layers. Correct it.\n{source}"
            ),
            Self::EmptyVendor { vendor } => write!(
                formatter,
                "The vendor {vendor} lists no crate. List its crates, or remove the vendor."
            ),
            Self::LayerDefinedElsewhere { name, layer } => write!(
                formatter,
                "[layers] gives {name} the layer {layer}, which only the order of the rule of \
                 foundation and [vendors] define. Remove the entry and list the crate there."
            ),
            Self::ListedTwice { name } => write!(
                formatter,
                "{name} is listed more than once among [layers], the order of the rule of \
                 foundation and [vendors]. List it once."
            ),
            Self::ServingCrateNotInLayers { name } => write!(
                formatter,
                "[serves] gives {name} a vendor, and [layers] does not list it. List the crate in \
                 [layers], or remove the entry, since a crate of [vendors] has its vendor there."
            ),
            Self::ServedVendorUnknown { name, vendor } => write!(
                formatter,
                "[serves] gives {name} the vendor {vendor}, which [vendors] does not list. Write \
                 the name of a vendor of [vendors]."
            ),
            Self::NoListingCrate => formatter.write_str(
                "vendors_listed_by lists no crate. List each crate that registers the vendors.",
            ),
            Self::ListingCrateWithoutLayer { name } => write!(
                formatter,
                "vendors_listed_by lists {name}, which the file gives no layer. List only crates \
                 that register the vendors, or give {name} a layer."
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Read(source) => Some(source),
            Self::Parse(source) => Some(source),
            Self::EmptyVendor { .. }
            | Self::LayerDefinedElsewhere { .. }
            | Self::ListedTwice { .. }
            | Self::ServingCrateNotInLayers { .. }
            | Self::ServedVendorUnknown { .. }
            | Self::NoListingCrate
            | Self::ListingCrateWithoutLayer { .. } => None,
        }
    }
}
