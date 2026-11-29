// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::rewrite::ClockId;

use super::*;

#[test]
fn engine_cycles_inputs_pair_every_engine_with_every_clock_that_xe_takes() {
    let engine = |instance| DrmXeEngineClassInstance {
        engine_instance: instance,
        ..Default::default()
    };
    let mut inputs = Vec::new();
    send_inputs(
        DRM_XE_DEVICE_QUERY_ENGINE_CYCLES,
        &[engine(0), engine(1)],
        &mut |input| {
            let cycles = DrmXeQueryEngineCycles::read_from_bytes(input).unwrap();
            inputs.push((cycles.eci.engine_instance, cycles.clockid));
        },
    );
    let clocks = [
        ClockId::Realtime,
        ClockId::Monotonic,
        ClockId::MonotonicRaw,
        ClockId::Boottime,
        ClockId::Tai,
    ];
    let expected: Vec<_> = [0, 1]
        .into_iter()
        .flat_map(|instance| clocks.map(|clock| (instance, clock.id())))
        .collect();
    assert_eq!(inputs, expected);
}
