// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::EngineClass;
use ftlproxy_core::walk::{DriverQueueState, Name, Residence, VmRef};
use ftlproxy_uapi_nouveau::{
    DrmNouveauChannelAlloc, DrmNouveauChannelFree, NOUVEAU_FIFO_ENGINE_BSP, NOUVEAU_FIFO_ENGINE_CE,
    NOUVEAU_FIFO_ENGINE_GR, NOUVEAU_FIFO_ENGINE_NVDEC, NOUVEAU_FIFO_ENGINE_PPP,
    NOUVEAU_FIFO_ENGINE_VP,
};
use ftlproxy_wire::Errno;

use super::{Seen, walked};
use crate::channel::{ChannelAlloc, ChannelFree};
use crate::{Use, engine_class};

fn channel_tail() -> [Seen; 20] {
    let mut tail = [const { Seen::Scalar }; 20];
    tail[0] = Seen::Names(
        0,
        Name::NewQueue {
            vm: VmRef::OfFile,
            unknown: Errno::EINVAL,
            state: DriverQueueState::new(0),
        },
    );
    tail[2] = Seen::Names(
        0,
        Name::NewObject {
            size: 4096,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::EINVAL,
            export_refused: None,
        },
    );
    tail
}

#[test]
fn a_channel_without_an_engine_runs_on_the_graphics_engine_of_the_vm_of_the_file() {
    let seen = walked::<ChannelAlloc>(DrmNouveauChannelAlloc::default());
    assert_eq!(
        seen[..3],
        [
            Seen::Placement(EngineClass::Render),
            Seen::Scalar,
            Seen::Scalar
        ]
    );
    assert_eq!(seen[3..], channel_tail());
}

#[test]
fn a_channel_that_asks_for_an_engine_reports_it_and_is_placed_by_its_class() {
    let alloc = DrmNouveauChannelAlloc {
        fb_ctxdma_handle: u32::MAX,
        tt_ctxdma_handle: NOUVEAU_FIFO_ENGINE_CE,
        ..Default::default()
    };
    let seen = walked::<ChannelAlloc>(alloc);
    assert_eq!(
        seen[..2],
        [
            Seen::Uses(Use::ChannelEngine(NOUVEAU_FIFO_ENGINE_CE)),
            Seen::Placement(EngineClass::Copy),
        ]
    );
    assert_eq!(seen[4..], channel_tail());
}

#[test]
fn an_engine_maps_to_the_class_of_the_work_that_it_runs() {
    assert_eq!(engine_class(NOUVEAU_FIFO_ENGINE_GR), EngineClass::Render);
    assert_eq!(engine_class(NOUVEAU_FIFO_ENGINE_CE), EngineClass::Copy);
    for engine in [
        NOUVEAU_FIFO_ENGINE_VP,
        NOUVEAU_FIFO_ENGINE_PPP,
        NOUVEAU_FIFO_ENGINE_BSP,
        NOUVEAU_FIFO_ENGINE_NVDEC,
    ] {
        assert_eq!(engine_class(engine), EngineClass::VideoDecode, "{engine}");
    }
    assert_eq!(engine_class(0x40), EngineClass::Unknown(0x40));
    assert_eq!(engine_class(u32::MAX), EngineClass::Unknown(u16::MAX));
}

#[test]
fn freeing_a_channel_closes_its_queue_and_an_unknown_channel_fails_as_in_nouveau() {
    assert_eq!(
        walked::<ChannelFree>(DrmNouveauChannelFree { channel: 3 }),
        [Seen::Names(
            3,
            Name::ClosedQueue {
                unknown: Errno::ENOENT
            }
        )]
    );
}
