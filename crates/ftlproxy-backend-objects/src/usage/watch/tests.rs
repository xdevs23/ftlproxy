// SPDX-License-Identifier: GPL-3.0-only

use crate::usage::tests::{EVERY, NONE, object, usage};

#[test]
fn a_watch_changes_its_object_and_what_its_vms_map_writable() {
    let usage = usage();
    assert_eq!(
        usage.used_by_watch(object(2)),
        [object(2), object(1), object(2)]
    );
    assert_eq!(
        usage.changed_by_watch(object(2), EVERY),
        [object(2), object(1)]
    );
    assert_eq!(usage.changed_by_watch(object(3), EVERY), [object(3)]);
    let first = Some(|selected| selected == object(1));
    assert_eq!(usage.changed_by_watch(object(2), first), [object(1)]);
    let message = "nothing is synced";
    assert_eq!(usage.changed_by_watch(object(2), NONE), [], "{message}");
}
