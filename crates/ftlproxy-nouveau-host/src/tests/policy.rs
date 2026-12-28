// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::policy::{Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Operation};
use ftlproxy_nouveau::Use;
use ftlproxy_nouveau::nr::GETPARAM;
use ftlproxy_nouveau::param::PARAMS;
use ftlproxy_uapi_nouveau::{
    NOUVEAU_FIFO_ENGINE_BSP, NOUVEAU_FIFO_ENGINE_CE, NOUVEAU_FIFO_ENGINE_GR,
    NOUVEAU_FIFO_ENGINE_NVDEC, NOUVEAU_FIFO_ENGINE_PPP, NOUVEAU_FIFO_ENGINE_VP,
    NOUVEAU_GEM_DOMAIN_COHERENT, NOUVEAU_GEM_DOMAIN_CPU, NOUVEAU_GEM_DOMAIN_GART,
    NOUVEAU_GEM_DOMAIN_MAPPABLE, NOUVEAU_GEM_DOMAIN_NO_SHARE, NOUVEAU_GEM_DOMAIN_VRAM,
};

use crate::NouveauHost;

#[derive(Debug)]
struct Foreign;

impl Feature for Foreign {}

#[test]
fn the_host_allows_every_parameter_domain_and_engine_that_nouveau_knows() {
    let params = PARAMS.map(|param| Use::Param(param.id.into()));
    let domains = [
        NOUVEAU_GEM_DOMAIN_CPU,
        NOUVEAU_GEM_DOMAIN_VRAM,
        NOUVEAU_GEM_DOMAIN_GART,
        NOUVEAU_GEM_DOMAIN_MAPPABLE,
        NOUVEAU_GEM_DOMAIN_COHERENT,
        NOUVEAU_GEM_DOMAIN_NO_SHARE,
    ]
    .map(Use::GemDomain);
    let engines = [
        NOUVEAU_FIFO_ENGINE_GR,
        NOUVEAU_FIFO_ENGINE_VP,
        NOUVEAU_FIFO_ENGINE_PPP,
        NOUVEAU_FIFO_ENGINE_BSP,
        NOUVEAU_FIFO_ENGINE_CE,
        NOUVEAU_FIFO_ENGINE_NVDEC,
    ]
    .map(Use::ChannelEngine);
    for used in params.into_iter().chain(domains).chain(engines) {
        assert_eq!(NouveauHost.check_use(&used), Ok(()), "{used:?}");
    }
}

#[test]
fn the_host_denies_an_engine_or_a_domain_that_nouveau_does_not_know_and_a_foreign_use() {
    for used in [
        Use::ChannelEngine(0x40),
        Use::ChannelEngine(NOUVEAU_FIFO_ENGINE_GR | NOUVEAU_FIFO_ENGINE_CE),
        Use::GemDomain(1 << 6),
        Use::Param(2),
    ] {
        assert_eq!(
            NouveauHost.check_use(&used),
            Err(UseDenied::Use),
            "{used:?}"
        );
    }
    assert!(matches!(
        NouveauHost.check_use(&Foreign),
        Err(UseDenied::ForeignUse(_))
    ));
}

#[test]
fn the_host_rewrites_no_reply() {
    let operation = Operation {
        nr: GETPARAM,
        selector: Some(PARAMS[0].id),
    };
    assert!(NouveauHost.host_rewrite(operation).is_none());
}
