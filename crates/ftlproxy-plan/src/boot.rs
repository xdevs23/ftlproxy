// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};

use crate::KernelLogRecord;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootRecord {
    pub plan: PlanService,
    pub failed_units: Vec<String>,
    pub missing_dependencies: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanService {
    pub load: String,
    pub active: String,
    pub result: String,
    pub invocation: Option<String>,
}

impl PlanService {
    #[must_use]
    pub fn started(&self) -> bool {
        self.invocation.is_some()
    }
}

impl KernelLogRecord for BootRecord {
    const PREFIX: &'static str = "ftlproxy-boot: ";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Record;

    #[test]
    fn boot_record_survives_the_console_and_is_no_step_record() {
        let record = BootRecord {
            plan: PlanService {
                load: "loaded".into(),
                active: "inactive".into(),
                result: "success".into(),
                invocation: None,
            },
            failed_units: vec!["missing.mount".into()],
            missing_dependencies: vec!["missing.service".into()],
        };
        let line = record.kmsg_line();
        let console = format!("[    4.5] {}\r", line.trim_start_matches("<5>").trim_end());
        assert_eq!(BootRecord::from_console(&console), Some(record));
        assert_eq!(Record::from_console(&console), None);
    }
}
