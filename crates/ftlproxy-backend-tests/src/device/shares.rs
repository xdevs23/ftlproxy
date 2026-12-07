// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;
use std::sync::Arc;

use ftlproxy_backend::Immediate;
use ftlproxy_host_driver::page_size;
use ftlproxy_wire::session::{ExportId, ObjectId};
use ftlproxy_wire::{Errno, Reply, Request, SessionId, SessionObject, ShareId};

use super::driver::Driver;
use super::fake::{GateControl, Ledgered, gated_executor};
use super::{Served, failed, identity_of, reply, serve_with};
use crate::xe_vendor;

const SHARE: ShareId = ShareId(0x5eed);

fn serve_shares() -> (Driver, Served, GateControl) {
    let (executor, gate) = gated_executor();
    let region = NonZeroU64::new(page_size().get());
    let (driver, served) = serve_with(executor, xe_vendor(), region, Arc::new(Immediate));
    (driver, served, gate)
}

fn export(session: SessionId, object: ObjectId, share: ShareId) -> Request<&'static [u8]> {
    Request::Export {
        object: SessionObject { session, object },
        share,
    }
}

fn release(exporter: SessionId, share: ShareId) -> Request<&'static [u8]> {
    Request::ReleaseShare { exporter, share }
}

fn done(frame: &mut [u8], id: u64) -> bool {
    matches!(reply(frame, id), Reply::Done)
}

impl Driver {
    /// Exports `object` under `share` through the gate of the executor.
    fn export(
        &mut self,
        gate: &GateControl,
        id: u64,
        object: SessionObject,
        share: ShareId,
    ) -> Vec<u8> {
        self.send(id, &export(object.session, object.object, share));
        gate.open_once();
        self.used(0)
    }

    fn import(&mut self, id: u64, session: SessionId, share: ShareId) -> Result<ObjectId, Errno> {
        let mut frame = self.request(id, &Request::Import { session, share });
        match reply(&mut frame, id) {
            Reply::Imported { object } => Ok(object),
            Reply::Failed(errno) => Err(errno),
            other => panic!("{other:?} answers no import"),
        }
    }

    fn close(&mut self, id: u64, session: SessionId) {
        let mut frame = self.request(id, &Request::CloseSession { session });
        assert!(matches!(reply(&mut frame, id), Reply::SessionClosed));
    }
}

#[test]
fn an_object_of_a_closed_exporter_is_imported_and_mapped_by_another_session() {
    let (mut driver, _served, gate) = serve_shares();
    let shmem = driver.backend_channel();
    let (exporter, importer) = (driver.open(1), driver.open(2));
    let object = driver.create_host_object(3, exporter);
    let shared = SessionObject {
        session: exporter,
        object,
    };
    assert!(done(&mut driver.export(&gate, 4, shared, SHARE), 4));
    driver.close(5, exporter);
    let received = driver.import(6, importer, SHARE).unwrap();
    let offset = driver.map(
        &shmem,
        7,
        SessionObject {
            session: importer,
            object: received,
        },
    );
    assert_eq!(offset, 0);
    assert_eq!(
        gate.ledgered(),
        [
            Ledgered::Exported(object, ExportId(1)),
            Ledgered::SessionEnded,
            Ledgered::Imported(ExportId(1), received),
        ],
        "the share holds the export after its exporter closed"
    );
}

#[test]
fn a_release_of_a_share_runs_after_the_export_before_it() {
    let (mut driver, _served, gate) = serve_shares();
    let (exporter, importer) = (driver.open(1), driver.open(2));
    let object = driver.create_host_object(3, exporter);
    driver.send(4, &export(exporter, object, SHARE));
    gate.entered.recv().unwrap();
    driver.send(5, &release(exporter, SHARE));
    let mut frame = driver.request(6, &Request::HoldAck(importer));
    assert!(
        matches!(reply(&mut frame, 6), Reply::Held),
        "the device took the release while the export runs, and left it unanswered"
    );
    gate.release.send(()).unwrap();
    assert!(done(&mut driver.used(0), 4), "the export goes first");
    assert!(done(&mut driver.used(0), 5), "the release finds the share");
    assert_eq!(
        gate.ledgered(),
        [
            Ledgered::Exported(object, ExportId(1)),
            Ledgered::Released(ExportId(1)),
        ]
    );
    assert_eq!(driver.import(7, importer, SHARE), Err(Errno::ENOENT));
}

#[test]
fn a_release_of_a_share_whose_exporter_closed_ends_the_share_and_keeps_its_imports() {
    let (mut driver, _served, gate) = serve_shares();
    let shmem = driver.backend_channel();
    let (exporter, importer) = (driver.open(1), driver.open(2));
    let object = driver.create_host_object(3, exporter);
    let shared = SessionObject {
        session: exporter,
        object,
    };
    assert!(done(&mut driver.export(&gate, 4, shared, SHARE), 4));
    let received = driver.import(5, importer, SHARE).unwrap();
    driver.close(6, exporter);
    let _exported_imported_and_ended = gate.ledgered();
    assert!(done(&mut driver.request(7, &release(exporter, SHARE)), 7));
    assert_eq!(gate.ledgered(), [Ledgered::Released(ExportId(1))]);
    assert_eq!(driver.import(8, importer, SHARE), Err(Errno::ENOENT));
    let mut frame = driver.request(9, &release(exporter, SHARE));
    assert_eq!(failed(&mut frame, 9), Some(Errno::ENOENT));
    let received = SessionObject {
        session: importer,
        object: received,
    };
    assert_eq!(driver.map(&shmem, 10, received), 0);
}

#[test]
fn a_hello_ends_the_shares_and_releases_their_exports() {
    let (mut driver, _served, gate) = serve_shares();
    let exporter = driver.open(1);
    let object = driver.create_host_object(2, exporter);
    let shared = SessionObject {
        session: exporter,
        object,
    };
    assert!(done(&mut driver.export(&gate, 3, shared, SHARE), 3));
    let _exported = gate.ledgered();
    assert!(identity_of(
        &mut driver.request(4, &Request::Hello { version: 1 }),
        4
    ));
    assert!(
        gate.ledgered().contains(&Ledgered::Released(ExportId(1))),
        "the restart released the export before the Hello was answered"
    );
    let importer = driver.open(5);
    assert_eq!(driver.import(6, importer, SHARE), Err(Errno::ENOENT));
    let mut frame = driver.request(7, &release(exporter, SHARE));
    assert_eq!(failed(&mut frame, 7), Some(Errno::ENOENT));
}

#[test]
fn an_export_that_ends_after_a_restart_is_released_and_never_shared() {
    let (mut driver, _served, gate) = serve_shares();
    let exporter = driver.open(1);
    let object = driver.create_host_object(2, exporter);
    driver.send(3, &export(exporter, object, SHARE));
    gate.entered.recv().unwrap();
    assert!(identity_of(
        &mut driver.request(4, &Request::Hello { version: 1 }),
        4
    ));
    gate.release.send(()).unwrap();
    assert_eq!(
        gate.ledgered_until_a_session_ends(),
        [
            Ledgered::Exported(object, ExportId(1)),
            Ledgered::Released(ExportId(1)),
            Ledgered::SessionEnded,
        ],
        "the export of the ended generation is released before its session ends"
    );
    let importer = driver.open(5);
    assert_eq!(driver.import(6, importer, SHARE), Err(Errno::ENOENT));
}

#[test]
fn a_share_id_in_use_is_refused_and_the_export_made_for_it_released() {
    let (mut driver, _served, gate) = serve_shares();
    let (exporter, importer) = (driver.open(1), driver.open(2));
    let first = driver.create_host_object(3, exporter);
    let second = driver.create_host_object(4, exporter);
    let shared = |object| SessionObject {
        session: exporter,
        object,
    };
    assert!(done(&mut driver.export(&gate, 5, shared(first), SHARE), 5));
    let mut frame = driver.export(&gate, 6, shared(second), SHARE);
    assert_eq!(failed(&mut frame, 6), Some(Errno::EEXIST));
    let received = driver.import(7, importer, SHARE).unwrap();
    assert_eq!(
        gate.ledgered(),
        [
            Ledgered::Exported(first, ExportId(1)),
            Ledgered::Exported(second, ExportId(2)),
            Ledgered::Released(ExportId(2)),
            Ledgered::Imported(ExportId(1), received),
        ],
        "the share keeps the object exported first"
    );
}

#[test]
fn an_unknown_share_is_neither_imported_nor_released() {
    let (mut driver, _served, gate) = serve_shares();
    let session = driver.open(1);
    assert_eq!(driver.import(2, session, SHARE), Err(Errno::ENOENT));
    let mut frame = driver.request(3, &release(session, SHARE));
    assert_eq!(failed(&mut frame, 3), Some(Errno::ENOENT));
    let mut frame = driver.request(4, &release(SessionId(99), SHARE));
    assert_eq!(failed(&mut frame, 4), Some(Errno::ENOENT));
    assert_eq!(gate.ledgered(), []);
}
