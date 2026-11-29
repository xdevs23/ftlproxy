// SPDX-License-Identifier: GPL-3.0-only

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    NotDetermined,
}

impl CheckStatus {
    #[must_use]
    pub fn of(passed: bool) -> CheckStatus {
        if passed {
            CheckStatus::Passed
        } else {
            CheckStatus::Failed
        }
    }
}

#[derive(Serialize)]
pub struct CheckResult<C> {
    pub check: C,
    pub status: CheckStatus,
}

impl<C> CheckResult<C> {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.status == CheckStatus::Passed
    }
}

pub fn results<C, const N: usize>(checks: [(C, CheckStatus); N]) -> Vec<CheckResult<C>> {
    (checks.into_iter())
        .map(|(check, status)| CheckResult { check, status })
        .collect()
}
