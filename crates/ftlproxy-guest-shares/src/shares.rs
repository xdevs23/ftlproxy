// SPDX-License-Identifier: GPL-3.0-only

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestShares<Text = &'static str> {
    pub store_disk: Text,
    pub input: Share<Text>,
    pub output: Share<Text>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share<Text = &'static str> {
    pub tag: Text,
    pub mount_point: Text,
}
