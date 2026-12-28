// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;

use ftlproxy_core::policy::UseDenied;
use ftlproxy_core::walk::{Feature, LengthOverflow};

use super::*;

#[derive(Debug)]
struct Flag;

impl Feature for Flag {}

#[derive(Debug)]
struct Privileged;

impl Feature for Privileged {
    fn errno(&self) -> Errno {
        Errno::EACCES
    }
}

#[derive(Debug)]
struct Unsupported;

impl Rule for Unsupported {
    fn errno(&self) -> Errno {
        Errno::EOPNOTSUPP
    }
}

#[test]
fn a_call_that_breaks_a_rule_fails_with_the_errno_of_the_rule() {
    let unsupported = Denied::Walk(WalkError::Visitor(&Unsupported));
    assert_eq!(unsupported.errno(), Errno::EOPNOTSUPP);
    assert_eq!(
        Denied::Walk(WalkError::Visitor(&LengthOverflow)).errno(),
        Errno::EINVAL
    );
}

#[test]
fn a_denied_use_fails_with_the_errno_of_the_feature_or_einval_for_a_foreign_use() {
    assert_eq!(
        Denied::Use(DeniedUse::new(Privileged, UseDenied::Use)).errno(),
        Errno::EACCES
    );
    assert_eq!(
        Denied::Use(DeniedUse::new(Flag, UseDenied::Use)).errno(),
        Errno::EINVAL
    );
    assert_eq!(
        Denied::Use(DeniedUse::new(
            Privileged,
            UseDenied::ForeignUse("made_up::Privileged"),
        ))
        .errno(),
        Errno::EINVAL
    );
}

#[test]
fn every_other_denial_fails_with_einval() {
    let size = WalkError::Size {
        struct_size: 8,
        got: 5,
    };
    let length = WalkError::Length(UnacceptedLength {
        min: 8,
        max: 8,
        got: 5,
    });
    let denials = [
        Denied::Unregistered(0x40),
        Denied::Walk(length),
        Denied::Walk(size),
        Denied::MustBeZero,
        Denied::Reserved,
        Denied::Segments,
        Denied::Use(DeniedUse::new(Flag, UseDenied::Use)),
    ];
    for denied in denials {
        assert_eq!(denied.errno(), Errno::EINVAL, "{denied}");
    }
}

#[test]
fn a_denial_shows_the_facts_that_it_is_made_of() {
    let unregistered = Denied::Unregistered(0x40).to_string();
    assert!(unregistered.contains("0x40"), "{unregistered}");
    let size = Denied::Walk(WalkError::Size {
        struct_size: 8,
        got: 5,
    })
    .to_string();
    assert!(size.contains('8') && size.contains('5'), "{size}");
    let exact = Denied::Walk(WalkError::Length(UnacceptedLength {
        min: 24,
        max: 24,
        got: 23,
    }))
    .to_string();
    assert!(exact.contains("24") && exact.contains("23"), "{exact}");
    let range = Denied::Walk(WalkError::Length(UnacceptedLength {
        min: 24,
        max: 16383,
        got: 20000,
    }))
    .to_string();
    assert!(
        ["24", "16383", "20000"]
            .iter()
            .all(|fact| range.contains(fact)),
        "{range}"
    );
    let rule = Denied::Walk(WalkError::Visitor(&LengthOverflow)).to_string();
    assert!(rule.contains("LengthOverflow"), "{rule}");
}

#[test]
fn each_denial_without_facts_has_a_text_of_its_own() {
    let denials = [Denied::MustBeZero, Denied::Reserved, Denied::Segments];
    let texts: BTreeSet<String> = denials.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), denials.len(), "{texts:?}");
    assert!(texts.iter().all(|text| !text.is_empty()), "{texts:?}");
}

#[test]
fn a_denied_use_is_named() {
    let denied = Denied::Use(DeniedUse::new(Flag, UseDenied::Use));
    assert_eq!(denied.to_string(), "the use Flag is not allowed");
}

#[test]
fn a_use_of_an_unknown_type_is_shown_with_the_name_of_its_type() {
    let denied = Denied::Use(DeniedUse::new(Flag, UseDenied::ForeignUse("made_up::Flag")));
    assert_eq!(
        denied.to_string(),
        "a use of the unknown type made_up::Flag"
    );
}
