// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_report::{Failed, Outcome};
use serde::Serialize;

use crate::Comparison;

#[derive(Serialize)]
pub struct Report<D, S, R, C> {
    pub device: Option<D>,
    pub checked: Option<C>,
    pub failed: Vec<Failed<S, R>>,
}

impl<D, S, R, C> Default for Report<D, S, R, C> {
    fn default() -> Self {
        Report {
            device: None,
            checked: None,
            failed: Vec::new(),
        }
    }
}

impl<D: Serialize, S: Serialize, R: Serialize, C: Comparison + Serialize> Outcome
    for Report<D, S, R, C>
{
    fn passed(&self) -> bool {
        self.failed.is_empty() && self.checked.as_ref().is_some_and(C::matched)
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_report::NextStep;

    use super::*;
    use crate::{check, input};

    #[derive(Serialize)]
    struct Write;

    impl NextStep for Write {
        fn next_step(&self) -> &'static str {
            "check the disk"
        }
    }

    #[test]
    fn a_run_passes_only_with_a_matched_comparison_and_without_a_failed_step() {
        let mut report = Report::<(), Write, u32, _>::default();
        assert!(!report.passed());
        report.checked = Some(check(&[input(0)]));
        assert!(!report.passed());
        report.checked = Some(check(&[]));
        assert!(report.passed());
        report
            .failed
            .push(Failed::found(Write, &"the disk is full"));
        assert!(!report.passed());
    }
}
