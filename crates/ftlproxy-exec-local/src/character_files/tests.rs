// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::sync::Arc;

use ftlproxy_executor::SessionGroup;
use ftlproxy_wire::{Errno, SessionId};

use super::CharacterFiles;

const SESSION: SessionId = SessionId(3);

fn file() -> Arc<File> {
    Arc::new(tempfile::tempfile().unwrap())
}

#[test]
fn a_session_names_the_listed_file_of_a_session_of_its_group() {
    let files = Arc::<CharacterFiles>::default();
    let group = SessionGroup::distinct();
    let listed = file();
    let listing = files.of_group(group).list(SESSION, listed.clone()).unwrap();
    let named = files.of_group(group).get(SESSION).unwrap();
    assert!(Arc::ptr_eq(&named, &listed));
    drop(listing);
    assert!(files.of_group(group).get(SESSION).is_none());
}

#[test]
fn a_session_names_no_file_of_a_session_of_another_group() {
    let files = Arc::<CharacterFiles>::default();
    let listing = files
        .of_group(SessionGroup::distinct())
        .list(SESSION, file())
        .unwrap();
    assert!(
        files
            .of_group(SessionGroup::distinct())
            .get(SESSION)
            .is_none()
    );
    drop(listing);
}

#[test]
fn a_session_that_its_group_lists_already_is_not_listed_again() {
    let group = Arc::<CharacterFiles>::default().of_group(SessionGroup::distinct());
    let listing = group.list(SESSION, file()).unwrap();
    let again = group.list(SESSION, file());
    assert!(matches!(again, Err(Errno::EEXIST)), "{again:?}");
    drop(listing);
}
