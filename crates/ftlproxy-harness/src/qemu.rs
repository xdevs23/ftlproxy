// SPDX-License-Identifier: GPL-3.0-only

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct MemoryMib(pub u64);

impl std::str::FromStr for MemoryMib {
    type Err = std::num::ParseIntError;

    fn from_str(text: &str) -> Result<MemoryMib, Self::Err> {
        text.parse().map(MemoryMib)
    }
}
