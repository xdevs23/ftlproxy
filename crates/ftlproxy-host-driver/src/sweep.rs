// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::fmt;

use ftlproxy_wire::Errno;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub nr: u32,
    pub args: Vec<u8>,
    pub segments: Vec<u8>,
    pub reply: Replied,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Replied {
    Returned { args: Vec<u8>, segments: Vec<u8> },
    Failed { args: Vec<u8>, errno: Errno },
    Refused { errno: Errno },
    Lost,
}

impl Replied {
    #[must_use]
    pub fn errno(&self) -> Option<Errno> {
        match self {
            Replied::Returned { .. } => None,
            Replied::Failed { errno, .. } | Replied::Refused { errno } => Some(*errno),
            Replied::Lost => Some(Errno::ECANCELED),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct JsonPointer(String);

impl JsonPointer {
    #[must_use]
    pub fn child(&self, token: impl fmt::Display) -> JsonPointer {
        let token = token.to_string().replace('~', "~0").replace('/', "~1");
        JsonPointer(format!("{}/{token}", self.0))
    }

    #[must_use]
    pub fn under(&self, prefix: &JsonPointer) -> JsonPointer {
        JsonPointer(format!("{}{}", prefix.0, self.0))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JsonPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait SweepReport {
    /// # Errors
    ///
    /// Fails when the report does not serialize.
    fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error>;

    /// # Errors
    ///
    /// Fails when `report` is not a report of the vendor.
    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_has_the_errno_of_its_failure_and_a_lost_session_that_of_a_gone_device() {
        let returned = Replied::Returned {
            args: Vec::new(),
            segments: Vec::new(),
        };
        let failed = Replied::Failed {
            args: Vec::new(),
            errno: Errno::EINVAL,
        };
        let refused = Replied::Refused { errno: Errno::EIO };
        assert_eq!(returned.errno(), None);
        assert_eq!(failed.errno(), Some(Errno::EINVAL));
        assert_eq!(refused.errno(), Some(Errno::EIO));
        assert_eq!(Replied::Lost.errno(), Some(Errno::ECANCELED));
    }
}
