// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::fixtures::{
    foundation_rule, listed, listing_crates, names, open_rules, serves, vendors,
};

fn ordered_rules() -> Rules {
    Rules {
        foundation: foundation_rule(),
        ..open_rules()
    }
}

fn layers_of(
    listed: BTreeMap<String, Layer>,
    rules: Rules,
    vendors: &BTreeMap<String, Vec<String>>,
) -> Result<Layers, Error> {
    Layers::new(
        listed,
        rules,
        vendors,
        &BTreeMap::new(),
        listing_crates(),
        BTreeSet::new(),
    )
}

fn vendors_with(vendor: &str, crates: &[&str]) -> BTreeMap<String, Vec<String>> {
    vendors()
        .into_iter()
        .chain([(vendor.to_owned(), names(crates))])
        .collect()
}

#[test]
fn text_of_every_layer_reads_back_as_the_layer() {
    for layer in Layer::ALL {
        assert_eq!(layer.to_string().parse(), Ok(layer));
    }
}

#[test]
fn text_that_is_no_layer_names_the_layers() {
    let error = "basement"
        .parse::<Layer>()
        .expect_err("basement is not a layer");

    assert_eq!(
        error.to_string(),
        "basement is not a layer. Write one of the layers: foundation, tools, worker, vendor, wiring."
    );
}

fn listed_with(name: &str, layer: Layer) -> BTreeMap<String, Layer> {
    listed()
        .into_iter()
        .chain([(name.to_owned(), layer)])
        .collect()
}

#[test]
fn order_of_the_foundation_rule_defines_the_crates_of_the_layer() {
    let layers =
        layers_of(listed(), ordered_rules(), &vendors()).expect("the layers are consistent");

    assert_eq!(layers.layer_of("early"), Some(Layer::Foundation));
    assert_eq!(layers.layer_of("late"), Some(Layer::Foundation));
}

#[test]
fn vendors_define_the_crates_of_the_layer_vendor() {
    let layers = layers_of(listed(), open_rules(), &vendors()).expect("the layers are consistent");

    for name in ["driver", "driver-uapi", "other-driver"] {
        assert_eq!(layers.layer_of(name), Some(Layer::Vendor), "{name}");
    }
}

#[test]
fn listed_layers_keep_their_crates() {
    let layers = layers_of(listed(), open_rules(), &vendors()).expect("the layers are consistent");

    assert_eq!(layers.layer_of("worker"), Some(Layer::Worker));
    assert_eq!(layers.layer_of("program"), Some(Layer::Wiring));
    assert_eq!(layers.layer_of("ghost"), None);
}

#[test]
fn crate_of_the_order_may_not_be_listed_twice() {
    let mut repeated = ordered_rules();
    repeated.foundation.order = names(&["early", "late", "early"]);

    let error = layers_of(listed(), repeated, &vendors()).expect_err("early is twice in the order");

    assert!(matches!(&error, Error::ListedTwice { name } if name == "early"));
    assert!(error.to_string().contains("early is listed more than once"));
}

#[test]
fn crate_may_not_be_listed_in_two_places() {
    let mut in_order_and_vendors = ordered_rules();
    in_order_and_vendors.foundation.order = names(&["early", "driver"]);
    let cases = [
        (
            "a vendor and the order",
            listed(),
            in_order_and_vendors,
            vendors(),
            "driver",
        ),
        (
            "[layers] and the order",
            listed_with("early", Layer::Tools),
            ordered_rules(),
            vendors(),
            "early",
        ),
        (
            "[layers] and a vendor",
            listed_with("driver", Layer::Tools),
            open_rules(),
            vendors(),
            "driver",
        ),
        (
            "two vendors",
            listed(),
            open_rules(),
            vendors_with("third", &["driver"]),
            "driver",
        ),
        (
            "one vendor",
            listed(),
            open_rules(),
            vendors_with("first", &["driver", "driver"]),
            "driver",
        ),
    ];

    for (case, listed, rules, vendors, twice) in cases {
        let error = layers_of(listed, rules, &vendors).expect_err(case);

        assert!(
            matches!(&error, Error::ListedTwice { name } if name == twice),
            "{case}: {error}"
        );
    }
}

#[test]
fn layers_of_the_order_and_the_vendors_may_not_be_given_in_the_listed_crates() {
    for layer in [Layer::Foundation, Layer::Vendor] {
        let error = layers_of(listed_with("new", layer), open_rules(), &vendors())
            .expect_err("the layer is defined elsewhere");

        assert!(matches!(
            &error,
            Error::LayerDefinedElsewhere { name, layer: found } if name == "new" && *found == layer
        ));
        assert!(
            error
                .to_string()
                .contains(&format!("gives new the layer {layer}"))
        );
    }
}

#[test]
fn vendor_must_list_a_crate() {
    let vendors = vendors_with("empty", &[]);

    let error = layers_of(listed(), open_rules(), &vendors).expect_err("the vendor is empty");

    assert!(matches!(&error, Error::EmptyVendor { vendor } if vendor == "empty"));
}

#[test]
fn vendor_of_a_crate_does_not_depend_on_the_order_of_the_list() {
    let reversed = vendors()
        .into_iter()
        .map(|(vendor, crates)| (vendor, crates.into_iter().rev().collect()))
        .collect();

    let layers = layers_of(listed(), open_rules(), &reversed).expect("the layers are consistent");

    assert_eq!(layers.vendor_of("driver"), Some("first"));
    assert_eq!(layers.vendor_of("driver-uapi"), Some("first"));
    assert_eq!(layers.vendor_of("other-driver"), Some("second"));
    assert_eq!(layers.vendor_of("early"), None);
}

#[test]
fn vendors_are_the_names_of_the_table() {
    let layers = layers_of(listed(), open_rules(), &vendors()).expect("the layers are consistent");

    assert_eq!(layers.vendors(), BTreeSet::from(["first", "second"]));
}

#[test]
fn crate_that_lists_the_vendors_must_have_a_layer() {
    let error = Layers::new(
        listed(),
        open_rules(),
        &vendors(),
        &BTreeMap::new(),
        BTreeSet::from(["missing".to_owned()]),
        BTreeSet::new(),
    )
    .expect_err("the listing crate has no layer");

    assert!(matches!(&error, Error::ListingCrateWithoutLayer { name } if name == "missing"));
}

#[test]
fn only_the_layers_without_driver_knowledge_name_no_vendor() {
    let names_no_vendor: Vec<Layer> = Layer::ALL
        .into_iter()
        .filter(|layer| layer.names_no_vendor())
        .collect();

    assert_eq!(
        names_no_vendor,
        [Layer::Foundation, Layer::Tools, Layer::Worker]
    );
}

fn document_with_rules(extra: &str) -> String {
    format!(
        "vendors_listed_by = [\"app\"]\n[layers]\napp = \"wiring\"\n[vendors]\n\
         [rules.foundation]\nmay_depend_on = []\norder = []\n\
         [rules.tools]\nmay_depend_on = [\"tools\"]\n\
         [rules.worker]\nmay_depend_on = [\"worker\"]\n\
         [rules.vendor]\nmay_depend_on = [\"vendor\"]\n\
         [rules.wiring]\nmay_depend_on = [\"wiring\"]\n{extra}"
    )
}

const DOCUMENT: &str = r#"
    vendors_listed_by = ["app"]

    [layers]
    app = "worker"
    first-test = "wiring"

    [serves]
    first-test = "first"

    [rules.foundation]
    may_depend_on = ["foundation"]
    order = ["early", "late"]

    [rules.tools]
    may_depend_on = ["foundation", "tools"]

    [rules.worker]
    may_depend_on = ["foundation"]

    [rules.vendor]
    may_depend_on = ["foundation", "vendor"]

    [rules.wiring]
    may_depend_on = ["foundation", "tools", "worker", "vendor", "wiring"]

    [vendors]
    first = ["driver"]

    [sources_without_vendor]
    directories = ["module/driver"]
"#;

#[test]
fn document_becomes_layers() {
    let layers =
        Layers::parse(DOCUMENT, Path::new("/repository")).expect("the document describes layers");

    assert_eq!(
        layers.crates().collect::<Vec<_>>(),
        ["app", "driver", "early", "first-test", "late"]
    );
    assert_eq!(layers.layer_of("app"), Some(Layer::Worker));
    assert_eq!(layers.layer_of("early"), Some(Layer::Foundation));
    assert_eq!(layers.layer_of("driver"), Some(Layer::Vendor));
    assert_eq!(layers.layer_of("first-test"), Some(Layer::Wiring));
    assert_eq!(layers.vendor_of("driver"), Some("first"));
    assert_eq!(layers.vendor_of("first-test"), Some("first"));
    assert_eq!(layers.vendor_of("app"), None);
    assert_eq!(layers.rules().foundation.order, names(&["early", "late"]));
    assert_eq!(
        layers.rules().may_depend_on(Layer::Worker),
        &HashSet::from([Layer::Foundation])
    );
    assert_eq!(layers.rules().may_depend_on(Layer::Wiring).len(), 5);
    assert_eq!(layers.listing_crates().collect::<Vec<_>>(), ["app"]);
    assert_eq!(
        layers.directories_without_vendor(),
        &BTreeSet::from([ListedDirectory {
            listed: "module/driver".into(),
            path: "/repository/module/driver".into(),
        }])
    );
}

#[test]
fn document_without_sources_without_vendor_lists_no_directory() {
    let layers =
        Layers::parse(&document_with_rules(""), Path::new("")).expect("the document is complete");

    assert!(layers.directories_without_vendor().is_empty());
}

#[test]
fn document_without_the_rule_of_a_layer_is_refused() {
    for layer in Layer::ALL {
        let table = format!("[rules.{layer}]\n");
        let text = document_with_rules("");
        let start = text.find(&table).expect("the document has the rule");
        let end = text[start + table.len()..]
            .find("[rules.")
            .map_or(text.len(), |next| start + table.len() + next);
        let without = format!("{}{}", &text[..start], &text[end..]);

        let error = Layers::parse(&without, Path::new("")).expect_err("a rule is missing");

        assert!(matches!(error, Error::Parse(_)), "{layer}");
        assert!(
            error.to_string().contains(&layer.to_string()),
            "{layer}: {error}"
        );
    }
}

#[test]
fn document_with_a_wrong_part_is_refused_with_the_part_named() {
    let cases = [
        (
            "an unknown layer",
            "[layers]\nearly = \"basement\"\n[rules]\n[vendors]\n".to_owned(),
            "basement",
        ),
        ("a missing table of rules", "[layers]\n".to_owned(), "rules"),
        (
            "a missing table of vendors",
            document_with_rules("").replace("[vendors]\n", ""),
            "vendors",
        ),
        (
            "a missing crate that lists the vendors",
            document_with_rules("").replace("vendors_listed_by = [\"app\"]\n", ""),
            "vendors_listed_by",
        ),
        (
            "an unknown key of a rule",
            document_with_rules("").replace("[rules.tools]\n", "[rules.tools]\nordre = []\n"),
            "ordre",
        ),
        (
            "an order in the rule of another layer than foundation",
            document_with_rules("").replace("[rules.worker]\n", "[rules.worker]\norder = []\n"),
            "order",
        ),
        (
            "a rule of a table that is no layer",
            document_with_rules("[rules.basement]\nmay_depend_on = []\n"),
            "basement",
        ),
        (
            "a switch of the retired tolerated edges",
            document_with_rules("").replace("[rules.tools]\n", "[rules.tools]\nenforced = true\n"),
            "enforced",
        ),
        (
            "an unknown table",
            document_with_rules("[members]\n"),
            "members",
        ),
        (
            "an unknown key of the sources without a vendor",
            document_with_rules("[sources_without_vendor]\ndirectory = []\n"),
            "directory",
        ),
    ];

    for (case, text, named) in cases {
        let error = Layers::parse(&text, Path::new("")).expect_err(case);

        assert!(matches!(error, Error::Parse(_)), "{case}");
        assert!(error.to_string().contains(named), "{case}: {error}");
    }
}

#[test]
fn crate_that_serves_a_vendor_is_a_crate_of_the_layers_and_serves_a_listed_vendor() {
    let unlisted = BTreeMap::from([("ghost".to_owned(), "first".to_owned())]);
    let unknown = BTreeMap::from([("worker".to_owned(), "third".to_owned())]);
    let of_a_vendor = BTreeMap::from([("driver".to_owned(), "first".to_owned())]);
    let layers_serving = |serves: &BTreeMap<String, String>| {
        Layers::new(
            listed(),
            open_rules(),
            &vendors(),
            serves,
            listing_crates(),
            BTreeSet::new(),
        )
    };

    assert!(matches!(
        layers_serving(&unlisted),
        Err(Error::ServingCrateNotInLayers { name }) if name == "ghost"
    ));
    assert!(matches!(
        layers_serving(&of_a_vendor),
        Err(Error::ServingCrateNotInLayers { name }) if name == "driver"
    ));
    assert!(matches!(
        layers_serving(&unknown),
        Err(Error::ServedVendorUnknown { name, vendor }) if name == "worker" && vendor == "third"
    ));
    let layers = layers_serving(&serves()).expect("the fixtures are consistent");
    assert_eq!(layers.vendor_of("first-test"), Some("first"));
}

#[test]
fn file_that_does_not_exist_is_a_failure_to_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-layers.toml");

    assert!(matches!(Layers::read(&path), Err(Error::Read(_))));
}
