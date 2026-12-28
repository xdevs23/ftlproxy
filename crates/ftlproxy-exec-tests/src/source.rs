// SPDX-License-Identifier: GPL-3.0-only

use std::cell::RefCell;
use std::collections::BTreeMap;

use ftlproxy_exec::{OpenError, Source};
use ftlproxy_exec_local::{Local, LocalOpenError, WakeSignal};
use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::PciConfigHeader;
use tempfile::NamedTempFile;

use crate::xe_vendor;

fn snapshot_of(driver: &str) -> NamedTempFile {
    let snapshot = Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "a device of the driver".into(),
        },
        identity: SnapshotIdentity {
            pci_config: PciConfigHeader([0; _]),
            drm: SnapshotDrm {
                major: 1,
                minor: 0,
                patch: 0,
                name: driver.into(),
                date: "0".into(),
                desc: String::new(),
            },
            character_minors: Vec::new(),
        },
        calls: Vec::new(),
        character_calls: BTreeMap::new(),
    };
    let file = NamedTempFile::new().unwrap();
    snapshot.write(file.path()).unwrap();
    file
}

fn picker(
    asked: &RefCell<Vec<Vec<u8>>>,
    vendor: Option<Vendor>,
) -> impl FnOnce(&[u8]) -> Option<Vendor> + '_ {
    move |name| {
        asked.borrow_mut().push(name.to_vec());
        vendor
    }
}

fn assert_no_vendor(error: &OpenError, source: &Source, driver: &str) {
    assert!(
        matches!(
            error,
            OpenError::PickVendor { opened, error } if opened == source && error.drm_name == driver.as_bytes()
        ),
        "{error:?}"
    );
}

#[test]
fn a_snapshot_opens_with_the_vendor_that_the_picker_gives_its_driver() {
    let file = snapshot_of("xe");
    let source = Source::Snapshot(file.path().into());
    let asked = RefCell::default();
    assert!(source.open(picker(&asked, Some(xe_vendor())), None).is_ok());
    assert_eq!(asked.take(), [b"xe".to_vec()]);
}

#[test]
fn a_driver_without_a_vendor_fails_the_opening_with_the_source_in_the_error() {
    let file = snapshot_of("xe");
    let source = Source::Snapshot(file.path().into());
    let asked = RefCell::default();
    let error = source.open(picker(&asked, None), None).err().unwrap();
    assert_no_vendor(&error, &source, "xe");
    assert_eq!(asked.take(), [b"xe".to_vec()]);
}

#[test]
fn a_snapshot_cannot_open_in_process_and_asks_no_vendor() {
    let file = snapshot_of("xe");
    let source = Source::Snapshot(file.path().into());
    let asked = RefCell::default();
    let opened = source.open_in_process(picker(&asked, Some(xe_vendor())), None);
    assert!(matches!(opened, Err(OpenError::NoDirectResidency(refused)) if refused == source));
    assert_eq!(asked.take(), Vec::<Vec<u8>>::new());
}

#[test]
fn an_emulation_opens_in_process_with_the_vendor_of_its_snapshot() {
    let file = snapshot_of("xe");
    let source = Source::Emulated(file.path().into());
    let asked = RefCell::default();
    let opened = source.open_in_process(picker(&asked, Some(xe_vendor())), None);
    assert!(opened.is_ok());
    assert_eq!(asked.take(), [b"xe".to_vec()]);
    let error = source.open(picker(&asked, None), None).err().unwrap();
    assert_no_vendor(&error, &source, "xe");
    assert_eq!(asked.take(), [b"xe".to_vec()]);
}

#[test]
fn a_render_node_that_fails_the_version_query_asks_no_vendor() {
    let file = NamedTempFile::new().unwrap();
    let asked = RefCell::default();
    let wake = WakeSignal::install().unwrap();
    let local = Local::open(
        file.path().into(),
        wake,
        None,
        picker(&asked, Some(xe_vendor())),
    );
    assert!(
        matches!(local, Err(LocalOpenError::VersionUnread(_))),
        "{:?}",
        local.err()
    );
    let source = Source::Node(file.path().into());
    let error = source
        .open(picker(&asked, Some(xe_vendor())), None)
        .err()
        .unwrap();
    assert!(
        matches!(
            &error,
            OpenError::OpenNode { opened, error: LocalOpenError::VersionUnread(_) } if *opened == source
        ),
        "{error:?}"
    );
    assert_eq!(asked.take(), Vec::<Vec<u8>>::new());
}

#[test]
fn a_render_node_that_does_not_exist_fails_to_open_without_asking_for_a_vendor() {
    let dir = tempfile::tempdir().unwrap();
    let asked = RefCell::default();
    let wake = WakeSignal::install().unwrap();
    let local = Local::open(
        dir.path().join("renderD128"),
        wake,
        None,
        picker(&asked, Some(xe_vendor())),
    );
    assert!(
        matches!(local, Err(LocalOpenError::NodeUnopened(_))),
        "{:?}",
        local.err()
    );
    assert_eq!(asked.take(), Vec::<Vec<u8>>::new());
}

#[test]
fn a_missing_snapshot_and_an_unserved_driver_each_have_their_own_next_step() {
    let missing = Source::Snapshot("/nonexistent/device.json".into());
    let unreadable = missing.open(picker(&RefCell::default(), Some(xe_vendor())), None);
    let unreadable = unreadable.err().unwrap();
    assert!(
        matches!(unreadable, OpenError::ReadSnapshot { .. }),
        "{unreadable:?}"
    );
    let file = snapshot_of("xe");
    let source = Source::Snapshot(file.path().into());
    let unserved = source.open(picker(&RefCell::default(), None), None);
    let unserved = unserved.err().unwrap();
    assert_ne!(unreadable.next_step(), unserved.next_step());
    assert!(unserved.next_step().contains("DRM driver"));
}
