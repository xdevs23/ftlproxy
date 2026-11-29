// SPDX-License-Identifier: GPL-3.0-only

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Codec {
    /// H.264, High profile.
    H264,
    /// HEVC, Main profile.
    Hevc,
    /// VP9, profile 0.
    Vp9,
    /// AV1, Main profile.
    Av1,
}

impl Codec {
    pub(crate) fn all() -> impl Iterator<Item = Codec> {
        Codec::value_variants().iter().copied()
    }
}
