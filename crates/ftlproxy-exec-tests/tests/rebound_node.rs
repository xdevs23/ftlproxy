// SPDX-License-Identifier: GPL-3.0-only

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ftlproxy_exec_local::{Local, WakeSignal};
use ftlproxy_executor::{Executor, SessionGroup, discard_events};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::{Errno, Health, SessionFile};

fn xe_vendor() -> Vendor {
    Vendor::from_drm_name(ftlproxy_xe::DRIVER_NAME.as_bytes()).unwrap()
}

fn driver_of(path: &Path, wake: WakeSignal) -> Vec<u8> {
    let name = RefCell::default();
    let opened = Local::open(path.to_owned(), wake, None, |driver: &[u8]| {
        *name.borrow_mut() = driver.to_vec();
        Some(xe_vendor())
    });
    assert!(opened.is_ok(), "{}: {:?}", path.display(), opened.err());
    name.take()
}

fn nodes_of_two_drivers(wake: WakeSignal) -> [PathBuf; 2] {
    let mut paths: Vec<PathBuf> = (fs::read_dir("/dev/dri").expect("the kernel has DRM nodes"))
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("card")
        })
        .collect();
    paths.sort();
    let first = paths.first().expect("a DRM node").clone();
    let first_driver = driver_of(&first, wake);
    let second = (paths.into_iter())
        .find(|path| driver_of(path, wake) != first_driver)
        .expect("a DRM node of a second driver");
    [first, second]
}

fn relink(link: &Path, target: &Path) {
    let next = link.with_extension("next");
    symlink(target, &next).unwrap();
    fs::rename(next, link).unwrap();
}

#[test]
fn a_node_that_another_driver_answers_on_after_the_open_is_lost_and_opens_no_session() {
    let wake = WakeSignal::install().unwrap();
    let [first, second] = nodes_of_two_drivers(wake);
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("render");
    relink(&link, &first);
    let local = Local::open(link.clone(), wake, None, |_: &[u8]| Some(xe_vendor())).unwrap();
    assert_eq!(local.health(), Health::Ok);

    relink(&link, &second);

    assert_eq!(local.health(), Health::Lost);
    assert_eq!(
        local
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render
            )
            .err(),
        Some(Errno::ENODEV)
    );
    assert_eq!(local.identity().err(), Some(Errno::ENODEV));

    relink(&link, &first);
    assert_eq!(local.health(), Health::Ok);
}
