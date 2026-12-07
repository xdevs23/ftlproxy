// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::fixtures::{
    depends, depends_as, foundation_rule, foundation_workspace, layers, layers_listing, open_rules,
    rule, workspace, workspace_of, workspace_without_vendor_list,
};
use crate::layers::Rules;
use crate::metadata::Kind;

fn result_of(verdict: &Verdict, layer: Layer) -> &RuleResult {
    verdict
        .results
        .iter()
        .find(|result| result.layer == layer)
        .expect("the layer has a rule")
}

fn violations_of(verdict: &Verdict, layer: Layer) -> &[Violation] {
    &result_of(verdict, layer).violations
}

#[test]
fn edge_that_breaks_a_rule_fails_with_its_facts() {
    let edge = depends_as("worker", "driver", &[Kind::Normal, Kind::Dev]);
    let layers = layers(Rules {
        worker: rule(&[Layer::Foundation, Layer::Worker]),
        ..open_rules()
    });

    let verdict = check(&workspace(vec![edge.clone()]), &layers);

    assert!(verdict.failed());
    assert_eq!(
        violations_of(&verdict, Layer::Worker),
        [Violation {
            edge,
            dependent_layer: Layer::Worker,
            dependency_layer: Layer::Vendor,
            cause: Cause::LayerNotAllowed,
        }]
    );
}

#[test]
fn crate_without_a_layer_fails() {
    let layers = layers_listing(&[("kept", Layer::Tools)]);

    let verdict = check(&workspace_of(&["kept", "new"]), &layers);

    assert!(verdict.failed());
    assert_eq!(verdict.problems, [Problem::NoLayer("new".to_owned())]);
}

#[test]
fn entry_without_a_crate_fails() {
    let layers = layers_listing(&[("kept", Layer::Tools), ("gone", Layer::Tools)]);

    let verdict = check(&workspace_of(&["kept"]), &layers);

    assert!(verdict.failed());
    assert_eq!(verdict.problems, [Problem::NoCrate("gone".to_owned())]);
}

#[test]
fn dependency_must_come_earlier_in_the_order_of_a_layer() {
    let layers = layers(Rules {
        foundation: foundation_rule(),
        ..open_rules()
    });

    let forward = check(
        &foundation_workspace(vec![depends("late", "early")]),
        &layers,
    );
    let backward = check(
        &foundation_workspace(vec![depends("early", "late")]),
        &layers,
    );

    assert!(!forward.failed());
    assert!(backward.failed());
    assert_eq!(
        violations_of(&backward, Layer::Foundation)[0].cause,
        Cause::LaterInOrder
    );
}

mod vendors {
    use super::*;

    fn vendor_layers() -> Layers {
        layers(Rules {
            vendor: rule(&[Layer::Foundation, Layer::Vendor]),
            ..open_rules()
        })
    }

    #[test]
    fn crate_may_depend_on_any_crate_of_its_vendor() {
        let edges = vec![
            depends("driver", "driver-uapi"),
            depends("driver-uapi", "driver"),
        ];

        let verdict = check(&workspace(edges), &vendor_layers());

        assert!(!verdict.failed());
        assert_eq!(violations_of(&verdict, Layer::Vendor), []);
    }

    #[test]
    fn crate_may_not_depend_on_a_crate_of_another_vendor() {
        for edge in [
            depends("driver", "other-driver"),
            depends("other-driver", "driver-uapi"),
        ] {
            let verdict = check(&workspace(vec![edge.clone()]), &vendor_layers());

            assert!(verdict.failed(), "{edge:?}");
            assert_eq!(
                violations_of(&verdict, Layer::Vendor),
                [Violation {
                    edge,
                    dependent_layer: Layer::Vendor,
                    dependency_layer: Layer::Vendor,
                    cause: Cause::OtherVendor,
                }]
            );
        }
    }

    #[test]
    fn crate_that_lists_the_vendors_depends_on_a_crate_of_each_vendor() {
        let edges = vec![
            depends("program", "driver-uapi"),
            depends("program", "other-driver"),
        ];

        let verdict = check(&workspace_without_vendor_list(edges), &layers(open_rules()));

        assert!(!verdict.failed());
        assert_eq!(verdict.problems, []);
    }

    #[test]
    fn vendor_that_the_crate_that_lists_the_vendors_does_not_depend_on_fails() {
        for edges in [
            vec![depends("program", "driver")],
            vec![
                depends("program", "driver"),
                depends_as("program", "other-driver", &[Kind::Dev]),
            ],
            vec![
                depends("program", "driver"),
                depends("worker", "other-driver"),
            ],
        ] {
            let verdict = check(
                &workspace_without_vendor_list(edges.clone()),
                &layers(open_rules()),
            );

            assert!(verdict.failed(), "{edges:?}");
            assert_eq!(
                verdict.problems,
                [Problem::VendorNotListed {
                    vendor: "second".to_owned(),
                    listing_crate: "program".to_owned(),
                }],
                "{edges:?}"
            );
        }
    }

    #[test]
    fn every_crate_that_lists_the_vendors_must_depend_on_each_vendor() {
        let layers = crate::layers::Layers::new(
            crate::fixtures::listed(),
            open_rules(),
            &crate::fixtures::vendors(),
            &crate::fixtures::serves(),
            ["program".to_owned(), "worker".to_owned()].into(),
            BTreeSet::new(),
        )
        .expect("the layers are consistent");
        let edges = vec![
            depends("program", "driver"),
            depends("program", "other-driver"),
            depends("worker", "driver"),
        ];

        let verdict = check(&workspace_without_vendor_list(edges), &layers);

        assert_eq!(
            verdict.problems,
            [Problem::VendorNotListed {
                vendor: "second".to_owned(),
                listing_crate: "worker".to_owned(),
            }]
        );
    }

    #[test]
    fn crate_may_not_depend_on_a_layer_that_the_rule_leaves_out() {
        let edge = depends("driver", "worker");

        let verdict = check(&workspace(vec![edge.clone()]), &vendor_layers());

        assert!(verdict.failed());
        assert_eq!(
            violations_of(&verdict, Layer::Vendor),
            [Violation {
                edge,
                dependent_layer: Layer::Vendor,
                dependency_layer: Layer::Worker,
                cause: Cause::LayerNotAllowed,
            }]
        );
    }

    #[test]
    fn crate_of_another_layer_that_serves_a_vendor_may_depend_on_the_crates_of_its_vendor() {
        let verdict = check(
            &workspace(vec![depends("first-test", "driver")]),
            &layers(open_rules()),
        );

        assert!(!verdict.failed());
    }

    #[test]
    fn crate_of_another_layer_that_serves_a_vendor_may_not_depend_on_another_vendor() {
        let edge = depends("first-test", "other-driver");

        let verdict = check(&workspace(vec![edge.clone()]), &layers(open_rules()));

        assert!(verdict.failed());
        assert_eq!(
            violations_of(&verdict, Layer::Wiring),
            [Violation {
                edge,
                dependent_layer: Layer::Wiring,
                dependency_layer: Layer::Vendor,
                cause: Cause::OtherVendor,
            }]
        );
    }

    #[test]
    fn crate_that_serves_no_vendor_may_depend_on_every_vendor() {
        let verdict = check(
            &workspace(vec![depends("program", "driver-uapi")]),
            &layers(open_rules()),
        );

        assert!(!verdict.failed());
    }
}
