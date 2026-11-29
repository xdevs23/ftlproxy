// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_host_driver::SessionCall;
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, DRM_XE_DEVICE_QUERY_ENGINES,
    DRM_XE_DEVICE_QUERY_UC_FW_VERSION, DrmXeDeviceQuery, DrmXeEngineClassInstance,
    DrmXeQueryEngineCycles, DrmXeQueryUcFwVersion, XE_QUERY_UC_TYPE_GUC_SUBMISSION,
    XE_QUERY_UC_TYPE_HUC,
};
use ftlproxy_wire::Called;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe::query::{ENGINE_CYCLES_CLOCKS, QUERIES};
use zerocopy::{FromBytes, IntoBytes};

use crate::query;

pub(crate) mod report;

pub(crate) fn run(call: &mut SessionCall<'_>) {
    let mut engines = Vec::new();
    for query in QUERIES {
        let Some(Called {
            result: Ok(_),
            args: sized,
        }) = call(DEVICE_QUERY, args(query.id, 0).as_bytes(), &[])
        else {
            continue;
        };
        let size = DrmXeDeviceQuery::read_from_bytes(&sized).map_or(0, |sized| sized.size);
        if size == 0 {
            continue;
        }
        let mut sent = Vec::new();
        if query.data.sends() {
            send_inputs(query.id, &engines, &mut |input| {
                let len = u32::try_from(input.len()).expect("an input is one query struct");
                let mut list = Vec::new();
                segment::push(&mut list, len)
                    .expect("a vector grows")
                    .copy_from_slice(input);
                sent.push(list);
            });
        } else {
            sent.push(Vec::new());
        }
        for sent in sent {
            let called = call(DEVICE_QUERY, args(query.id, size).as_bytes(), &sent);
            if query.id == DRM_XE_DEVICE_QUERY_ENGINES
                && let Some(Called {
                    result: Ok(mut returned),
                    ..
                }) = called
                && let Some(Ok(data)) = Segments::new(&mut returned).next()
            {
                engines = query::engines(data).map_or_else(|_| Vec::new(), Iterator::collect);
            }
        }
    }
}

fn send_inputs(id: u32, engines: &[DrmXeEngineClassInstance], input: &mut dyn FnMut(&[u8])) {
    match id {
        DRM_XE_DEVICE_QUERY_ENGINE_CYCLES => engine_cycles_inputs(engines, input),
        DRM_XE_DEVICE_QUERY_UC_FW_VERSION => uc_fw_version_inputs(input),
        _ => {}
    }
}

fn engine_cycles_inputs(engines: &[DrmXeEngineClassInstance], input: &mut dyn FnMut(&[u8])) {
    for eci in engines {
        for clock in ENGINE_CYCLES_CLOCKS {
            let cycles = DrmXeQueryEngineCycles {
                eci: *eci,
                clockid: clock.id(),
                ..Default::default()
            };
            input(cycles.as_bytes());
        }
    }
}

fn uc_fw_version_inputs(input: &mut dyn FnMut(&[u8])) {
    for uc_type in [XE_QUERY_UC_TYPE_GUC_SUBMISSION, XE_QUERY_UC_TYPE_HUC] {
        let version = DrmXeQueryUcFwVersion {
            uc_type: u16::try_from(uc_type).expect("the firmware types of the uAPI fit in 16 bits"),
            ..Default::default()
        };
        input(version.as_bytes());
    }
}

fn args(query: u32, size: u32) -> DrmXeDeviceQuery {
    DrmXeDeviceQuery {
        query,
        size,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
