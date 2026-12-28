// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_exec_snapshot::{Snapshot, SnapshotIdentity};
use ftlproxy_host_driver::sweep::{Recorded, SweepReport};
use ftlproxy_host_driver::{UnservedDriver, pick_vendor};
use ftlproxy_vendors_host::Vendor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Decoded {
    pub identity: Identity,
    pub queries: Value,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Identity {
    pci: Pci,
    drm: Drm,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Pci {
    vendor: String,
    device: String,
    revision: String,
    class: String,
    subsystem_vendor: String,
    subsystem_device: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Drm {
    name: String,
    version: String,
    date: String,
    desc: String,
}

impl Identity {
    pub(crate) fn vendor(&self) -> Result<Vendor, UnservedDriver> {
        pick_vendor(self.drm.name.as_bytes(), Vendor::from_drm_name)
    }
}

impl Decoded {
    pub(crate) fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

pub(crate) fn snapshot(snapshot: &Snapshot, vendor: Vendor) -> Result<Decoded, serde_json::Error> {
    decode(identity(&snapshot.identity), &snapshot.calls, &vendor)
}

fn decode(
    identity: Identity,
    calls: &[Recorded],
    reporter: &dyn SweepReport,
) -> Result<Decoded, serde_json::Error> {
    Ok(Decoded {
        identity,
        queries: reporter.report_sweep(calls)?,
    })
}

fn identity(identity: &SnapshotIdentity) -> Identity {
    let config = &identity.pci_config;
    let drm = &identity.drm;
    Identity {
        pci: Pci {
            vendor: format!("{:04x}", config.vendor()),
            device: format!("{:04x}", config.device()),
            revision: format!("{:02x}", config.revision()),
            class: format!("{:06x}", config.class()),
            subsystem_vendor: format!("{:04x}", config.subsystem_vendor()),
            subsystem_device: format!("{:04x}", config.subsystem()),
        },
        drm: Drm {
            name: drm.name.clone(),
            version: format!("{}.{}.{}", drm.major, drm.minor, drm.patch),
            date: drm.date.clone(),
            desc: drm.desc.clone(),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use ftlproxy_exec_snapshot::{Origin, SnapshotDrm};
    use ftlproxy_host_driver::sweep::{JsonPointer, Replied};
    use ftlproxy_uapi::linux::{PCI_CLASS_PROG, PCI_DEVICE_ID, PCI_VENDOR_ID};
    use ftlproxy_wire::{Errno, PCI_CONFIG_HEADER_LEN, PciConfigHeader};
    use serde_json::json;

    use super::*;

    pub(crate) struct StandIn;

    impl SweepReport for StandIn {
        fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error> {
            let calls: Vec<Value> = calls
                .iter()
                .map(|call| match &call.reply {
                    Replied::Returned { args, segments } => json!([call.nr, args, segments]),
                    Replied::Failed { errno, .. } => json!([call.nr, "failed", errno.get()]),
                    Replied::Refused { errno } => json!([call.nr, "refused", errno.get()]),
                    Replied::Lost => json!([call.nr, "lost"]),
                })
                .collect();
            Ok(calls.into())
        }

        fn guest_rewritten(
            &self,
            report: &Value,
        ) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
            let keys = report
                .as_object()
                .into_iter()
                .flat_map(|report| report.keys());
            Ok(keys.map(|key| JsonPointer::default().child(key)).collect())
        }
    }

    pub(crate) fn snapshot_of(name: &str, calls: Vec<Recorded>) -> Snapshot {
        let mut pci_config = PciConfigHeader([0; PCI_CONFIG_HEADER_LEN]);
        let mut put = |offset: u32, bytes: &[u8]| {
            let offset = usize::try_from(offset).unwrap();
            pci_config.0[offset..offset + bytes.len()].copy_from_slice(bytes);
        };
        put(PCI_VENDOR_ID, &0x1234u16.to_le_bytes());
        put(PCI_DEVICE_ID, &0xabcdu16.to_le_bytes());
        put(PCI_CLASS_PROG, &[0, 0, 3]);
        Snapshot {
            format: Snapshot::FORMAT,
            origin: Origin::Synthetic {
                description: "test".into(),
            },
            identity: SnapshotIdentity {
                pci_config,
                drm: SnapshotDrm {
                    major: 1,
                    minor: 1,
                    patch: 0,
                    name: name.into(),
                    date: "0".into(),
                    desc: "a device".into(),
                },
                character_minors: Vec::new(),
            },
            calls,
            character_calls: BTreeMap::new(),
        }
    }

    #[test]
    fn the_report_of_the_reporter_is_under_queries_beside_the_identity() {
        let call = |nr, reply| Recorded {
            nr,
            args: vec![1],
            segments: Vec::new(),
            reply,
        };
        let einval = Errno::new(22).unwrap();
        let snapshot = snapshot_of(
            "stand-in",
            vec![
                call(
                    1,
                    Replied::Returned {
                        args: vec![2],
                        segments: vec![3],
                    },
                ),
                call(
                    2,
                    Replied::Failed {
                        args: vec![2],
                        errno: einval,
                    },
                ),
                call(3, Replied::Refused { errno: einval }),
                call(4, Replied::Lost),
            ],
        );
        let identity = identity(&snapshot.identity);
        assert_eq!(
            decode(identity, &snapshot.calls, &StandIn).unwrap(),
            Decoded {
                identity: Identity {
                    pci: Pci {
                        vendor: "1234".into(),
                        device: "abcd".into(),
                        revision: "00".into(),
                        class: "030000".into(),
                        subsystem_vendor: "0000".into(),
                        subsystem_device: "0000".into(),
                    },
                    drm: Drm {
                        name: "stand-in".into(),
                        version: "1.1.0".into(),
                        date: "0".into(),
                        desc: "a device".into(),
                    },
                },
                queries: json!([
                    [1, [2], [3]],
                    [2, "failed", 22],
                    [3, "refused", 22],
                    [4, "lost"]
                ]),
            }
        );
    }
}
