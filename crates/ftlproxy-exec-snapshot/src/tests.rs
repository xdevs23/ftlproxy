// SPDX-License-Identifier: GPL-3.0-only

use super::*;

const RETURNED: u32 = 0;
const FAILED: u32 = 1;
const REFUSED: u32 = 2;
const LOST: u32 = 3;
const SENT: &[u8] = b"sent";
const LIST: &[u8] = b"list";
const AFTER: &[u8] = b"after";
const RETURNS: &[u8] = b"returns";

fn identity() -> DeviceIdentity<Vec<u8>> {
    DeviceIdentity {
        pci_config: PciConfigHeader(std::array::from_fn(|index| u8::try_from(index).unwrap())),
        drm: DrmVersion {
            major: 1,
            minor: 2,
            patch: 3,
            name: b"stand-in".to_vec(),
            date: b"0".to_vec(),
            desc: b"A stand-in for a device".to_vec(),
        },
    }
}

struct StandInExecutor;

impl Executor for StandInExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(&self, _: Events) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(StandInSession))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        Err(Errno::ENOENT)
    }

    fn display_files(&self) -> Option<&dyn ftlproxy_executor::DisplayFiles> {
        None
    }
}

struct StandInSession;

impl Session for StandInSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let SessionRequest::Call { nr, .. } = request else {
            return Err(Errno::ENOENT.into());
        };
        let result = match nr {
            RETURNED => Ok(RETURNS.to_vec()),
            FAILED => Err(Errno::EINVAL),
            REFUSED => return Err(Errno::ENOMEM.into()),
            _ => return Err(CallError::Lost),
        };
        let called = Called {
            result,
            args: AFTER.to_vec(),
        };
        Ok(SessionReply::Executed(Executed {
            called,
            fence: None,
            banned_queue: None,
            bind_queue: None,
        }))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

fn sweep(call: &mut SessionCall<'_>) {
    for nr in [RETURNED, FAILED, REFUSED, LOST] {
        let _reply = call(nr, SENT, LIST);
    }
}

fn captured() -> Snapshot {
    let origin = Origin::Synthetic {
        description: "a stand-in for a device".into(),
    };
    Snapshot::capture(&StandInExecutor, origin, sweep).unwrap()
}

#[test]
fn a_snapshot_records_every_call_of_the_sweep_with_its_reply() {
    let snapshot = captured();
    assert_eq!(snapshot.identity.drm.name, "stand-in");
    let recorded = |nr, reply| Recorded {
        nr,
        args: SENT.to_vec(),
        segments: LIST.to_vec(),
        reply,
    };
    assert_eq!(
        snapshot.calls,
        [
            recorded(
                RETURNED,
                Replied::Returned {
                    args: AFTER.to_vec(),
                    segments: RETURNS.to_vec(),
                }
            ),
            recorded(
                FAILED,
                Replied::Failed {
                    args: AFTER.to_vec(),
                    errno: Errno::EINVAL,
                }
            ),
            recorded(
                REFUSED,
                Replied::Refused {
                    errno: Errno::ENOMEM
                }
            ),
            recorded(LOST, Replied::Lost),
        ]
    );
}

#[test]
fn a_snapshot_stores_an_error_number_as_the_number_and_rejects_0() {
    let refused = Replied::Refused { errno: Errno::EIO };
    let stored = serde_json::json!({ "refused": { "errno": 5 } });
    assert_eq!(serde_json::to_value(&refused).unwrap(), stored);
    assert_eq!(serde_json::from_value::<Replied>(stored).unwrap(), refused);
    let zero = serde_json::json!({ "refused": { "errno": 0 } });
    assert!(serde_json::from_value::<Replied>(zero).is_err());
}

#[test]
fn a_replayed_snapshot_answers_its_calls_and_survives_its_file() {
    let snapshot = captured();
    let file = tempfile::NamedTempFile::new().unwrap();
    snapshot.write(file.path()).unwrap();
    let replay = Replay::new(Snapshot::read(file.path()).unwrap());
    assert_eq!(replay.identity().unwrap(), identity());

    let mut session = replay.open(discard_events()).unwrap();
    for call in &snapshot.calls {
        let called = session.call(call.nr, &call.args, &call.segments);
        assert_eq!(replied(&called.map(|executed| executed.called)), call.reply);
    }
    assert!(matches!(
        session.call(RETURNED, b"unrecorded", LIST),
        Err(CallError::Refused(Errno::EIO))
    ));
}

#[test]
fn a_replayed_snapshot_replies_as_a_device_only_with_a_recorded_reply_of_the_device() {
    let snapshot = captured();
    let replay_of_calls = |numbers: &[u32]| {
        Replay::new(Snapshot {
            calls: snapshot
                .calls
                .iter()
                .filter(|call| numbers.contains(&call.nr))
                .cloned()
                .collect(),
            ..snapshot.clone()
        })
    };

    assert!(!replay_of_calls(&[]).replies());
    assert!(!replay_of_calls(&[REFUSED, LOST]).replies());
    assert!(replay_of_calls(&[FAILED]).replies());
    assert!(replay_of_calls(&[RETURNED]).replies());
}

#[test]
fn a_snapshot_of_another_format_does_not_load() {
    let snapshot = Snapshot {
        format: Snapshot::FORMAT + 1,
        ..captured()
    };
    let file = tempfile::NamedTempFile::new().unwrap();
    snapshot.write(file.path()).unwrap();
    assert!(Snapshot::read(file.path()).is_err());
}

#[test]
fn a_snapshot_with_its_format_under_the_old_name_loads() {
    let snapshot = captured();
    let mut json = serde_json::to_value(&snapshot).unwrap();
    let format = json.as_object_mut().unwrap().remove("format").unwrap();
    json["protocol"] = format;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), json.to_string()).unwrap();
    assert_eq!(Snapshot::read(file.path()).unwrap(), snapshot);
}
