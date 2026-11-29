// SPDX-License-Identifier: GPL-3.0-only

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidencyKind {
    #[default]
    Mirrored,
    Direct,
}

impl std::fmt::Display for ResidencyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ResidencyKind::Mirrored => "mirrored",
            ResidencyKind::Direct => "direct",
        })
    }
}

impl std::str::FromStr for ResidencyKind {
    type Err = UnknownResidency;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "mirrored" => Ok(ResidencyKind::Mirrored),
            "direct" => Ok(ResidencyKind::Direct),
            _ => Err(UnknownResidency),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownResidency;

impl std::fmt::Display for UnknownResidency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown residency; choose mirrored or direct")
    }
}

impl std::error::Error for UnknownResidency {}

#[cfg(test)]
mod tests {
    use super::ResidencyKind;

    #[test]
    fn residency_text_selects_a_kind_or_fails() {
        assert_eq!("mirrored".parse(), Ok(ResidencyKind::Mirrored));
        assert_eq!("direct".parse(), Ok(ResidencyKind::Direct));
        assert!("remote".parse::<ResidencyKind>().is_err());
    }
}
