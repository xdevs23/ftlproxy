// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::{FactObject, Name, ObjectFact, Residence, VmRef};
use ftlproxy_uapi_nouveau::{
    DrmNouveauGemCpuFini, DrmNouveauGemCpuPrep, DrmNouveauGemInfo, DrmNouveauGemNew,
    NOUVEAU_GEM_CPU_PREP_NOWAIT, NOUVEAU_GEM_CPU_PREP_WRITE, NOUVEAU_GEM_DOMAIN_GART,
    NOUVEAU_GEM_DOMAIN_NO_SHARE, NOUVEAU_GEM_DOMAIN_VRAM,
};
use ftlproxy_wire::Errno;

use super::{Seen, refusal, walked};
use crate::gem::{CpuFini, CpuPrep, GemInfo, GemNew};
use crate::{Refusal, Use};

fn gem_new(size: u64, domain: u32) -> DrmNouveauGemNew {
    DrmNouveauGemNew {
        info: DrmNouveauGemInfo {
            size,
            domain,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn new_object(size: u64, vm_private: bool) -> Seen {
    Seen::Names(
        0,
        Name::NewObject {
            size,
            residence: Residence::Host,
            vm: vm_private.then_some(VmRef::OfFile),
            unknown: Errno::EINVAL,
            export_refused: vm_private.then_some(Errno::EPERM),
        },
    )
}

#[test]
fn a_new_object_lives_on_the_host_in_whole_pages_and_its_reply_carries_guest_facts() {
    let seen = walked::<GemNew>(gem_new(
        5000,
        NOUVEAU_GEM_DOMAIN_VRAM | NOUVEAU_GEM_DOMAIN_GART,
    ));
    assert_eq!(
        seen,
        [
            Seen::Uses(Use::GemDomain(NOUVEAU_GEM_DOMAIN_VRAM)),
            Seen::Uses(Use::GemDomain(NOUVEAU_GEM_DOMAIN_GART)),
            Seen::Scalar,
            Seen::ObjectFact(FactObject::New, ObjectFact::Size),
            new_object(8192, false),
            Seen::Scalar,
            Seen::ObjectFact(FactObject::New, ObjectFact::MmapOffset),
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
        ]
    );
}

#[test]
fn an_object_that_is_never_shared_belongs_to_the_vm_of_the_file_and_refuses_export() {
    let seen = walked::<GemNew>(gem_new(4096, NOUVEAU_GEM_DOMAIN_NO_SHARE));
    assert!(seen.contains(&new_object(4096, true)), "{seen:?}");
}

#[test]
fn an_object_without_bytes_or_beyond_the_last_page_or_with_an_unknown_domain_is_refused() {
    for size in [0, u64::MAX] {
        assert_eq!(
            refusal::<GemNew>(gem_new(size, NOUVEAU_GEM_DOMAIN_GART)),
            (Refusal::ObjectSize, Errno::EINVAL)
        );
    }
    assert_eq!(
        refusal::<GemNew>(gem_new(4096, 1 << 6)),
        (Refusal::UnknownDomain, Errno::EINVAL)
    );
}

#[test]
fn the_reply_of_an_object_query_carries_the_facts_of_the_guest_for_the_handle_of_the_caller() {
    let info = DrmNouveauGemInfo {
        handle: 7,
        ..Default::default()
    };
    let object = FactObject::Handle(7);
    assert_eq!(
        walked::<GemInfo>(info),
        [
            Seen::Names(7, Name::Object),
            Seen::Scalar,
            Seen::ObjectFact(object, ObjectFact::Size),
            Seen::Scalar,
            Seen::ObjectFact(object, ObjectFact::MmapOffset),
            Seen::Scalar,
            Seen::Scalar,
        ]
    );
}

#[test]
fn a_cpu_access_names_its_object_and_takes_only_the_flags_that_nouveau_knows() {
    let prep = DrmNouveauGemCpuPrep {
        handle: 3,
        flags: NOUVEAU_GEM_CPU_PREP_NOWAIT | NOUVEAU_GEM_CPU_PREP_WRITE,
    };
    assert_eq!(
        walked::<CpuPrep>(prep),
        [Seen::Names(3, Name::Object), Seen::Scalar]
    );
    let unknown = DrmNouveauGemCpuPrep {
        handle: 3,
        flags: 2,
    };
    assert_eq!(
        refusal::<CpuPrep>(unknown),
        (Refusal::UnknownFlag, Errno::EINVAL)
    );
    assert_eq!(
        walked::<CpuFini>(DrmNouveauGemCpuFini { handle: 3 }),
        [Seen::Names(3, Name::Object)]
    );
}
