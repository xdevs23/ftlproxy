// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Operation};
use ftlproxy_nouveau::Use;
use ftlproxy_nouveau::param::param;
use ftlproxy_uapi_nouveau::{
    NOUVEAU_FIFO_ENGINE_BSP, NOUVEAU_FIFO_ENGINE_CE, NOUVEAU_FIFO_ENGINE_GR,
    NOUVEAU_FIFO_ENGINE_NVDEC, NOUVEAU_FIFO_ENGINE_PPP, NOUVEAU_FIFO_ENGINE_VP,
    NOUVEAU_GEM_DOMAIN_COHERENT, NOUVEAU_GEM_DOMAIN_CPU, NOUVEAU_GEM_DOMAIN_GART,
    NOUVEAU_GEM_DOMAIN_MAPPABLE, NOUVEAU_GEM_DOMAIN_NO_SHARE, NOUVEAU_GEM_DOMAIN_VRAM,
};

use crate::NouveauHost;

impl Policy for NouveauHost {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        match used.downcast::<Use>() {
            Some(known) if allowed(*known) => Ok(()),
            Some(_) => Err(UseDenied::Use),
            None => Err(UseDenied::ForeignUse(used.type_name())),
        }
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}

fn allowed(used: Use) -> bool {
    match used {
        Use::Param(id) => param(id).is_some(),
        Use::GemDomain(domain) => matches!(
            domain,
            NOUVEAU_GEM_DOMAIN_CPU
                | NOUVEAU_GEM_DOMAIN_VRAM
                | NOUVEAU_GEM_DOMAIN_GART
                | NOUVEAU_GEM_DOMAIN_MAPPABLE
                | NOUVEAU_GEM_DOMAIN_COHERENT
                | NOUVEAU_GEM_DOMAIN_NO_SHARE
        ),
        Use::ChannelEngine(engine) => matches!(
            engine,
            NOUVEAU_FIFO_ENGINE_GR
                | NOUVEAU_FIFO_ENGINE_VP
                | NOUVEAU_FIFO_ENGINE_PPP
                | NOUVEAU_FIFO_ENGINE_BSP
                | NOUVEAU_FIFO_ENGINE_CE
                | NOUVEAU_FIFO_ENGINE_NVDEC
        ),
    }
}
