// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::{CallerMemory, CallerSpan};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;

use super::gem::gem_create;
use super::vm::userptr;
use super::{PAGE, Seen, walked};
use crate::gem::GemCreate;
use crate::vm::VmBind;

#[test]
fn caller_memory_is_a_whole_number_of_pages_and_not_none() {
    let memory = CallerMemory::new(0x7000, 0x3000, PAGE, true).unwrap();
    let pages = (
        memory.addr(),
        memory.pages().get(),
        memory.size(),
        memory.writable(),
    );
    assert_eq!(pages, (0x7000, 3, 0x3000, true));
    assert_eq!(CallerMemory::new(0x7008, 0x1000, PAGE, true), None);
    assert_eq!(CallerMemory::new(0x7000, 0x1001, PAGE, false), None);
    assert_eq!(CallerMemory::new(0x7000, 0, PAGE, false), None);
}

#[test]
fn caller_memory_counts_pages_of_the_page_size_it_is_given() {
    let large = NonZeroU64::new(0x4000).unwrap();
    let memory = CallerMemory::new(0x8000, 0xc000, large, false).unwrap();
    assert_eq!((memory.pages().get(), memory.size()), (3, 0xc000));
    assert_eq!(memory.page_size(), large);
    assert_eq!(CallerMemory::new(0x7000, 0x4000, large, false), None);
    assert_eq!(CallerMemory::new(0x8000, 0x1000, large, false), None);
}

#[test]
fn a_walk_leaves_the_pages_of_an_object_and_of_memory_to_its_visitor() {
    let wb = const { narrow(DRM_XE_GEM_CPU_CACHING_WB) };
    let create = DrmXeGemCreate {
        size: 0x1001,
        ..gem_create(1, wb, 0)
    };
    let denied = |seen: &Seen| matches!(seen, Seen::Denied(_));
    assert!(!walked::<GemCreate>(create).iter().any(denied));
    let seen = walked::<VmBind>(userptr(0, 0, 0x7008, 0x1800));
    let span = CallerSpan {
        addr: 0x7008,
        len: 0x1800,
        writable: true,
    };
    assert!(seen.contains(&Seen::MemoryObject(span)), "{seen:?}");
}
