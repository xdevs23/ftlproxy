// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{
    IOCTL_POINTER_TREE, IOCTL_UNION_OP, PointerGroup, PointerItem, PointerTree, UnionOp, UnionOpIn,
    UnionOpOut,
};
use ftlproxy_wire::Errno;
use zerocopy::{FromBytes, IntoBytes};

use super::FileVmSetup;
use crate::memory_tests::FIRST_ID;

#[test]
fn union_ioctl_preserves_output_arm_on_success_and_restores_all_input_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let obj_a = setup.create(0);
    let obj_b = setup.create(0);
    let data_ptr = setup.write_at(0x100, b"hello");
    let tail_ptr = setup.write_at(0x200, b"world!");

    let input = UnionOpIn {
        handle: obj_a,
        must_be_zero: 0,
        data_ptr,
        data_len: 5,
        tail_handle: obj_b,
        tail_ptr,
        tail_len: 6,
        pad: 0,
    };
    let expected_out = UnionOpOut {
        result_id: 77,
        status: 0xDEAD_BEEF,
        sequence: 0x1122_3344_5566_7788,
    };
    setup.host.union_out = Some(expected_out);

    let mut arg = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    setup.forward(IOCTL_UNION_OP, &mut arg).unwrap();

    let sent = setup.host.sent.last().unwrap();
    let sent_in = UnionOpIn::read_from_bytes(&sent.args).unwrap();
    assert_eq!(sent_in.handle, FIRST_ID);
    assert_eq!(sent_in.tail_handle, FIRST_ID + 1);
    assert_eq!((sent_in.data_ptr, sent_in.tail_ptr), (0, 0));
    assert_eq!(sent.segments, [b"hello".to_vec(), b"world!".to_vec()]);

    let out = UnionOpOut::read_from_bytes(&arg.as_bytes()[..size_of::<UnionOpOut>()]).unwrap();
    assert_eq!(out, expected_out, "output arm bytes are preserved");
    let after = UnionOpIn::read_from_bytes(arg.as_bytes()).unwrap();
    assert_eq!(after.data_len, 5);
    assert_eq!(after.tail_handle, obj_b, "non-overlapping handle restored");
    assert_eq!(after.tail_ptr, tail_ptr, "non-overlapping pointer restored");
    assert_eq!(after.tail_len, 6);

    setup.host.fail_next = Some(Errno::EINVAL);
    let mut failed = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    assert_eq!(
        setup.forward(IOCTL_UNION_OP, &mut failed),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        UnionOpIn::read_from_bytes(failed.as_bytes()).unwrap(),
        input,
        "all input fields are restored on failure"
    );
}

#[test]
fn pointer_tree_marshals_nested_segments_depth_first_and_aligns_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let obj_a = setup.create(0);
    let obj_b = setup.create(0);

    let blob0 = setup.write_at(0x100, b"abc");
    let blob1 = setup.write_at(0x120, b"de");
    let blob2 = setup.write_at(0x140, b"fghij");
    let tail = setup.write_at(0x160, b"tail");

    let items0 = setup.write_at(
        0x200,
        &[
            PointerItem {
                tag: 1,
                data_len: 3,
                data: blob0,
            },
            PointerItem {
                tag: 2,
                data_len: 2,
                data: blob1,
            },
        ],
    );
    let items1 = setup.write_at(
        0x280,
        &[PointerItem {
            tag: 3,
            data_len: 5,
            data: blob2,
        }],
    );
    let group0 = setup.write_at(
        0x300,
        &PointerGroup {
            handle: obj_a,
            num_items: 2,
            items: items0,
        },
    );
    let group1 = setup.write_at(
        0x340,
        &PointerGroup {
            handle: obj_b,
            num_items: 1,
            items: items1,
        },
    );
    let groups_ptr = setup.write_at(0x380, &[group0, group1]);

    let original = PointerTree {
        num_groups: 2,
        tail_len: 4,
        groups: groups_ptr,
        tail_blob: tail,
    };
    let mut tree = original;
    setup.forward(IOCTL_POINTER_TREE, &mut tree).unwrap();
    assert_eq!(tree, original, "pointers restored on success");

    let sent = setup.host.sent.last().unwrap();
    let sent_tree = PointerTree::read_from_bytes(&sent.args).unwrap();
    assert_eq!((sent_tree.groups, sent_tree.tail_blob), (0, 0));
    assert_eq!(sent.segments.len(), 7);
    let sent_groups = <[PointerGroup; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    assert_eq!(
        sent_groups,
        [
            PointerGroup {
                handle: FIRST_ID,
                num_items: 2,
                items: 0,
            },
            PointerGroup {
                handle: FIRST_ID + 1,
                num_items: 1,
                items: 0,
            },
        ]
    );
    let sent_items0 = <[PointerItem; 2]>::read_from_bytes(&sent.segments[1]).unwrap();
    assert_eq!((sent_items0[0].tag, sent_items0[0].data), (1, 0));
    assert_eq!((sent_items0[1].tag, sent_items0[1].data), (2, 0));
    assert_eq!(sent.segments[2], b"abc");
    assert_eq!(sent.segments[3], b"de");
    let sent_items1 = <[PointerItem; 1]>::read_from_bytes(&sent.segments[4]).unwrap();
    assert_eq!((sent_items1[0].tag, sent_items1[0].data), (3, 0));
    assert_eq!(sent.segments[5], b"fghij");
    assert_eq!(sent.segments[6], b"tail");

    setup.host.fail_next = Some(Errno::ENOMEM);
    let mut failed = original;
    assert_eq!(
        setup.forward(IOCTL_POINTER_TREE, &mut failed),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        failed, original,
        "pointers restored and nested segments consumed cleanly on failure"
    );
}
