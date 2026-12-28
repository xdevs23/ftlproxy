// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_host_driver::HostDriver;
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_nouveau::nr::GETPARAM;
use ftlproxy_uapi_nouveau::{DrmNouveauGetparam, NOUVEAU_GETPARAM_FB_SIZE};
use ftlproxy_wire::{Called, Errno, SessionFile};
use zerocopy::{FromBytes, IntoBytes};

use crate::NouveauHost;

fn region_size(
    reply: impl Fn(DrmNouveauGetparam) -> Option<Called<Vec<u8>>>,
) -> Result<Option<NonZeroU64>, RegionSizeError> {
    NouveauHost.shared_region_size(&mut |file, nr, args, segments| {
        assert_eq!(file, SessionFile::Render);
        assert_eq!(nr, GETPARAM);
        assert_eq!(segments, [0u8; 0]);
        let asked = DrmNouveauGetparam::read_from_bytes(args).unwrap();
        assert_eq!(asked.param, u64::from(NOUVEAU_GETPARAM_FB_SIZE));
        reply(asked)
    })
}

fn returning(value: u64) -> impl Fn(DrmNouveauGetparam) -> Option<Called<Vec<u8>>> {
    move |asked| {
        let returned = DrmNouveauGetparam { value, ..asked };
        Some(Called {
            result: Ok(Vec::new()),
            args: returned.as_bytes().to_vec(),
        })
    }
}

#[test]
fn the_shared_region_covers_twice_the_vram_that_nouveau_reports() {
    assert_eq!(
        region_size(returning(12 << 30)),
        Ok(NonZeroU64::new(32 << 30))
    );
    assert_eq!(region_size(returning(0)), Ok(None));
}

#[test]
fn a_failed_or_lost_query_of_the_vram_has_no_region() {
    let failed = |asked: DrmNouveauGetparam| {
        Some(Called {
            result: Err(Errno::EIO),
            args: asked.as_bytes().to_vec(),
        })
    };
    assert_eq!(
        region_size(failed),
        Err(RegionSizeError::Failed(Errno::EIO))
    );
    assert_eq!(region_size(|_| None), Err(RegionSizeError::NotRun));
    let short = |_| {
        Some(Called {
            result: Ok(Vec::new()),
            args: Vec::from([0; 4]),
        })
    };
    assert_eq!(region_size(short), Err(RegionSizeError::Malformed));
}
