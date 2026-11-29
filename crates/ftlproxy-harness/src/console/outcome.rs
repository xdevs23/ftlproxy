// SPDX-License-Identifier: GPL-3.0-only

use std::{cmp, fmt};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Passed,
    Failed,
    Incomplete,
}

impl Outcome {
    pub(crate) fn of_all(outcomes: impl IntoIterator<Item = Outcome>) -> Option<Outcome> {
        outcomes.into_iter().reduce(Outcome::and)
    }

    pub(crate) fn and(self, other: Outcome) -> Outcome {
        let severity = |outcome: &Outcome| match outcome {
            Outcome::Passed => 0,
            Outcome::Incomplete => 1,
            Outcome::Failed => 2,
        };
        cmp::max_by_key(self, other, severity)
    }

    pub(crate) fn exit_status(self) -> u8 {
        match self {
            Outcome::Passed => 0,
            Outcome::Failed => 1,
            Outcome::Incomplete => 3,
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Incomplete => "incomplete",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_runs_fail_if_one_fails_and_are_incomplete_if_one_is_incomplete() {
        use Outcome::{Failed, Incomplete, Passed};
        for (outcomes, all) in [
            (&[Passed, Passed][..], Some(Passed)),
            (&[Passed, Incomplete, Passed][..], Some(Incomplete)),
            (&[Incomplete, Failed, Passed][..], Some(Failed)),
            (&[][..], None),
        ] {
            assert_eq!(
                Outcome::of_all(outcomes.iter().copied()),
                all,
                "{outcomes:?}"
            );
        }
    }
}
