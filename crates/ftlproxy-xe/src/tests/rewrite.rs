// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::rewrite::{Bracket, ClockId, Malformed, SystemMemory};
use ftlproxy_uapi::linux::{CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME_COARSE};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use zerocopy::{FromBytes, IntoBytes};

use crate::query::ENGINE_CYCLES_CLOCKS;
use crate::rewrite;
use ftlproxy_xe_test_support::{mem_regions_data, region};

#[test]
fn mem_regions_reports_the_guest_system_memory_and_passes_vram_through() {
    let sysmem = DRM_XE_MEM_REGION_CLASS_SYSMEM;
    let vram = DRM_XE_MEM_REGION_CLASS_VRAM;
    let host_sysmem = region(sysmem, 0, 64 << 30, 3 << 30);
    let vram0 = region(vram, 1, 12 << 30, 1 << 20);
    let mut data = mem_regions_data(&[host_sysmem, vram0]);
    let memory = SystemMemory {
        total: 8 << 30,
        used: 4096,
    };
    rewrite::mem_regions(&mut data, memory).unwrap();
    let mut guest_sysmem = host_sysmem;
    guest_sysmem.total_size = 8 << 30;
    guest_sysmem.used = 4096;
    assert_eq!(data, mem_regions_data(&[guest_sysmem, vram0]));
}

#[test]
fn mem_regions_data_must_hold_its_regions() {
    let sysmem = DRM_XE_MEM_REGION_CLASS_SYSMEM;
    let mut data = mem_regions_data(&[region(sysmem, 0, 1, 0)]);
    data[0] = 2;
    let memory = SystemMemory { total: 0, used: 0 };
    assert_eq!(rewrite::mem_regions(&mut data, memory), Err(Malformed));
}

#[test]
fn engine_cycles_moves_the_timestamp_into_the_middle_of_the_call() {
    let host = DrmXeQueryEngineCycles {
        eci: DrmXeEngineClassInstance {
            engine_class: const { narrow(DRM_XE_ENGINE_CLASS_RENDER) },
            ..Default::default()
        },
        clockid: ClockId::Monotonic.id(),
        width: 64,
        engine_cycles: 123_456,
        cpu_timestamp: 999_999_999,
        cpu_delta: 50,
    };
    let mut data = host.as_bytes().to_vec();
    let clock = Bracket {
        before: 1_000,
        after: 1_400,
    };
    rewrite::engine_cycles(&mut data, clock).unwrap();
    let guest = DrmXeQueryEngineCycles::read_from_bytes(&data).unwrap();
    assert_eq!((guest.cpu_timestamp, guest.cpu_delta), (1_200, 250));
    assert_eq!(
        (guest.engine_cycles, guest.width, guest.clockid),
        (123_456, 64, ClockId::Monotonic.id())
    );
    assert_eq!(
        rewrite::engine_cycles_clock(&data),
        Some(ClockId::Monotonic)
    );
    assert_eq!(
        rewrite::engine_cycles(&mut data[1..], clock),
        Err(Malformed)
    );
}

fn engine_cycles_with_clock(clockid: i32) -> [u8; size_of::<DrmXeQueryEngineCycles>()] {
    let cycles = DrmXeQueryEngineCycles {
        clockid,
        ..Default::default()
    };
    cycles.as_bytes().try_into().unwrap()
}

#[test]
fn engine_cycles_takes_the_clocks_of_its_list() {
    for clock in ENGINE_CYCLES_CLOCKS {
        let data = engine_cycles_with_clock(clock.id());
        assert_eq!(rewrite::engine_cycles_clock(&data), Some(clock));
    }
}

#[test]
fn engine_cycles_refuses_a_clock_that_is_not_in_its_list() {
    let outside = [
        CLOCK_PROCESS_CPUTIME_ID.cast_signed(),
        CLOCK_REALTIME_COARSE.cast_signed(),
        -1,
        99,
    ];
    for clockid in outside {
        assert!(
            !ENGINE_CYCLES_CLOCKS
                .iter()
                .any(|clock| clock.id() == clockid)
        );
        let data = engine_cycles_with_clock(clockid);
        assert_eq!(rewrite::engine_cycles_clock(&data), None);
    }
    let data = engine_cycles_with_clock(ClockId::Monotonic.id());
    assert_eq!(rewrite::engine_cycles_clock(&data[1..]), None);
}
