// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_MEM_REGION_CLASS_SYSMEM, DRM_XE_MEM_REGION_CLASS_VRAM, DRM_XE_QUERY_GT_TYPE_MEDIA,
};
use ftlproxy_xe_test_support::{mem_regions_data, region};
use zerocopy::IntoBytes;

use super::*;

#[test]
fn the_gt_list_has_the_gts_that_its_header_counts() {
    let gt = |gt_id, ip_ver_major| DrmXeGt {
        gt_id,
        ip_ver_major,
        ..Default::default()
    };
    let mut data = [2u32, 0].as_bytes().to_vec();
    for gt in [gt(0, 20), gt(1, 20)] {
        data.extend_from_slice(gt.as_bytes());
    }
    let listed = |data: &[u8]| {
        let gts = gt_list(data)?;
        Ok(gts
            .map(|gt| (gt.gt_id, gt.ip_ver_major))
            .collect::<Vec<_>>())
    };
    assert_eq!(listed(&data), Ok(Vec::from([(0, 20), (1, 20)])));
    assert_eq!(listed(&data[..data.len() - 1]), Err(Malformed));
}

#[test]
fn the_coherent_pat_is_that_of_the_platform_of_the_main_gt() {
    let gt = |type_, ip_ver_major| DrmXeGt {
        type_: narrow(type_),
        ip_ver_major,
        ..Default::default()
    };
    let pat = |main_major| {
        let gts = [
            gt(DRM_XE_QUERY_GT_TYPE_MEDIA, 30),
            gt(DRM_XE_QUERY_GT_TYPE_MAIN, main_major),
        ];
        let data = [[2u32, 0].as_bytes(), gts.as_bytes()].concat();
        coherent_pat(&data)
    };
    assert_eq!(pat(20), Ok(1));
    assert_eq!(pat(30), Ok(1));
    assert_eq!(pat(12), Err(UnknownDevice::GenerationUnlisted(12)));
    let media_only = [
        [1u32, 0].as_bytes(),
        gt(DRM_XE_QUERY_GT_TYPE_MEDIA, 20).as_bytes(),
    ]
    .concat();
    assert_eq!(
        coherent_pat(&media_only),
        Err(UnknownDevice::GenerationUnreported)
    );
    assert_eq!(
        coherent_pat([2u32, 0].as_bytes()),
        Err(UnknownDevice::ReplyMalformed)
    );
}

#[test]
fn the_main_gt_is_the_first_gt_of_the_main_type() {
    let gt = |type_, gt_id| DrmXeGt {
        type_: narrow(type_),
        gt_id,
        ..Default::default()
    };
    let gts = [
        gt(DRM_XE_QUERY_GT_TYPE_MEDIA, 0),
        gt(DRM_XE_QUERY_GT_TYPE_MAIN, 1),
        gt(DRM_XE_QUERY_GT_TYPE_MAIN, 2),
    ];
    let data = |gts: &[DrmXeGt]| {
        let count = u32::try_from(gts.len()).unwrap();
        [[count, 0].as_bytes(), gts.as_bytes()].concat()
    };
    let main = |data: &[u8]| main_gt(data).map(|gt| gt.map(|gt| gt.gt_id));
    assert_eq!(main(&data(&gts)), Ok(Some(1)));
    assert_eq!(main(&data(&gts[..1])), Ok(None), "no main GT");
    assert_eq!(main([1u32, 0].as_bytes()), Err(Malformed));
}

#[test]
fn the_region_is_twice_the_next_power_of_two_of_all_vram() {
    let sysmem = DRM_XE_MEM_REGION_CLASS_SYSMEM;
    let vram = DRM_XE_MEM_REGION_CLASS_VRAM;
    let regions = [
        region(sysmem, 0, 64 << 30, 0),
        region(vram, 1, 12 << 30, 0),
        region(vram, 2, 4 << 30, 0),
    ];
    let size = |regions: &[DrmXeMemRegion]| region_size(&mem_regions_data(regions));
    assert_eq!(size(&regions[..2]), Ok(NonZeroU64::new(32 << 30)));
    assert_eq!(size(&regions), Ok(NonZeroU64::new(32 << 30)));
    assert_eq!(size(&regions[..1]), Ok(None), "no VRAM, no region");
    let huge = [region(vram, 1, u64::MAX, 0), region(vram, 2, 1, 0)];
    assert_eq!(size(&huge), Err(Malformed));
}

#[test]
fn a_listed_reply_lists_exactly_the_elements_it_counts() {
    let sysmem = DRM_XE_MEM_REGION_CLASS_SYSMEM;
    let regions = [region(sysmem, 0, 1, 0), region(sysmem, 1, 2, 0)];
    let mut data = mem_regions_data(&regions);
    let listed: Vec<u16> = mem_regions(&data)
        .unwrap()
        .map(|region| region.instance)
        .collect();
    assert_eq!(listed, [0, 1]);
    data[0] = 3;
    assert!(mem_regions(&data).is_err());
    data[0] = 1;
    assert!(mem_regions(&data).is_err(), "data after them");
    assert!(engines(&data[..4]).is_err());
}
