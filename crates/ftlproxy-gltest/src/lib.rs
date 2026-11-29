// SPDX-License-Identifier: GPL-3.0-only

#![deny(clippy::multiple_unsafe_ops_per_block)]

pub mod egl;
pub mod error;
pub mod pci;
pub mod render;
pub mod report;
pub mod scene;

#[cfg(feature = "plan-contract")]
#[must_use]
pub fn plan_contract_report(renderer: &str) -> String {
    let mut report = report::Report::default();
    report.device = Some(report::Gpu {
        function: pci::Function {
            pci_address: "0001:00:00.0".to_owned(),
            vendor_id: 0x1234,
            device_id: 0xabcd,
        },
        gl: Some(report::Gl {
            renderer: renderer.to_owned(),
            version: "4.6 (Core Profile) Mesa 26.2.5".to_owned(),
        }),
    });
    ftlproxy_report::to_json(&report)
}
