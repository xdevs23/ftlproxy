// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::policy::{Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Operation};

use crate::NvidiaHost;

#[derive(Debug)]
struct Foreign;

impl Feature for Foreign {}

#[test]
fn a_use_of_another_vendor_is_foreign_and_no_reply_is_rewritten() {
    assert!(matches!(
        NvidiaHost.check_use(&Foreign),
        Err(UseDenied::ForeignUse(_))
    ));
    let operation = Operation {
        nr: 0,
        selector: None,
    };
    assert!(NvidiaHost.host_rewrite(operation).is_none());
}
