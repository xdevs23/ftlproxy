// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use super::{batch, in_process, setup, speed};

pub(super) enum Found {
    Setup(setup::Found),
    Batch(batch::Found),
    InProcess(in_process::Found),
    Speed(speed::Found),
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Found::Setup(found) => found.fmt(f),
            Found::Batch(found) => found.fmt(f),
            Found::InProcess(found) => found.fmt(f),
            Found::Speed(found) => found.fmt(f),
        }
    }
}

pub(super) fn hex_list(addresses: &[u64]) -> String {
    let hex: Vec<String> = addresses.iter().map(|addr| format!("{addr:#x}")).collect();
    hex.join(", ")
}
