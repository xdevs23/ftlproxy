// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Channels: `CHANNEL_ALLOC` and `CHANNEL_FREE`, after `drivers/gpu/drm/nouveau/nouveau_abi16.c`.
//! A channel is a queue of the implicit VM of the file.

use ftlproxy_core::EngineClass;
use ftlproxy_core::walk::{DriverQueueState, Name, Residence, Visitor, VmRef, Walk};
use ftlproxy_uapi_nouveau::{DrmNouveauChannelAlloc, DrmNouveauChannelFree};
use ftlproxy_wire::Errno;

use crate::{PAGE_SIZE, Use, engine_class};

/// The engine that a call of `CHANNEL_ALLOC` asks for: the kernel reads `tt_ctxdma_handle` as an
/// engine when `fb_ctxdma_handle` is `~0`, and gives the channel the graphics engine otherwise.
fn requested_engine(s: &DrmNouveauChannelAlloc) -> Option<u32> {
    (s.fb_ctxdma_handle == u32::MAX).then_some(s.tt_ctxdma_handle)
}

pub(crate) struct ChannelAlloc;

impl Walk for ChannelAlloc {
    type Struct = DrmNouveauChannelAlloc;

    fn walk<V: Visitor>(s: &mut DrmNouveauChannelAlloc, v: &mut V) -> Result<(), V::Error> {
        match requested_engine(s) {
            Some(engine) => {
                v.uses(Use::ChannelEngine(engine))?;
                v.placement(engine_class(engine))?;
            }
            None => v.placement(EngineClass::Render)?,
        }
        v.scalar(&mut s.fb_ctxdma_handle)?;
        v.scalar(&mut s.tt_ctxdma_handle)?;
        let queue = Name::NewQueue {
            vm: VmRef::OfFile,
            unknown: Errno::EINVAL,
            state: DriverQueueState::new(0),
        };
        v.names(zerocopy::transmute_mut!(&mut s.channel), queue)?;
        v.scalar(&mut s.pushbuf_domains)?;
        let notifier = Name::NewObject {
            size: PAGE_SIZE,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::EINVAL,
            export_refused: None,
        };
        v.names(&mut s.notifier_handle, notifier)?;
        for subchannel in &mut s.subchan {
            v.scalar(&mut subchannel.handle)?;
            v.scalar(&mut subchannel.grclass)?;
        }
        v.scalar(&mut s.nr_subchan)
    }
}

pub(crate) struct ChannelFree;

impl Walk for ChannelFree {
    type Struct = DrmNouveauChannelFree;

    fn walk<V: Visitor>(s: &mut DrmNouveauChannelFree, v: &mut V) -> Result<(), V::Error> {
        v.names(
            zerocopy::transmute_mut!(&mut s.channel),
            Name::ClosedQueue {
                unknown: Errno::ENOENT,
            },
        )
    }
}
