// SPDX-License-Identifier: GPL-3.0-only

//! The walks refuse what the guest may not ask of the resource manager and report no use, so a use
//! that reaches the policy is foreign.

use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Operation};

use crate::NvidiaHost;

impl Policy for NvidiaHost {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        Err(UseDenied::ForeignUse(used.type_name()))
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}
