// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi_xe::DRM_XE_MEM_REGION_CLASS_VRAM;
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment;
use ftlproxy_xe_test_support::{mem_regions_data, region};

use super::*;

type Reply = Called<Vec<u8>>;

type Size = Result<Option<NonZeroU64>, RegionSizeError>;

fn answer(result: Result<Vec<u8>, Errno>, size: u32) -> Reply {
    let args = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_MEM_REGIONS,
        size,
        ..Default::default()
    };
    Called {
        result,
        args: args.as_bytes().to_vec(),
    }
}

fn sized(size: u32) -> Reply {
    answer(Ok(Vec::new()), size)
}

fn mem_regions(vram: &[u64]) -> Vec<u8> {
    let regions: Vec<_> = (1..)
        .zip(vram)
        .map(|(instance, &total_size)| {
            region(DRM_XE_MEM_REGION_CLASS_VRAM, instance, total_size, 0)
        })
        .collect();
    mem_regions_data(&regions)
}

fn replies(data: &[u8]) -> [Reply; 2] {
    let len = u32::try_from(data.len()).unwrap();
    let mut list = Vec::new();
    segment::append(&mut list, data).unwrap();
    [sized(len), answer(Ok(list), len)]
}

fn ask(replies: impl IntoIterator<Item = Reply>) -> (Vec<(u32, u32)>, Size) {
    let mut replies = replies.into_iter();
    let mut issued = Vec::new();
    let size = shared_region_size(&mut |nr, args, segments| {
        assert_eq!(nr, DEVICE_QUERY);
        assert!(segments.is_empty(), "the query sends no data");
        let args = DrmXeDeviceQuery::read_from_bytes(args).unwrap();
        issued.push((args.query, args.size));
        replies.next()
    });
    (issued, size)
}

#[test]
fn the_size_of_the_region_comes_from_the_query_for_its_size_and_then_for_its_data() {
    let data = mem_regions(&[12 << 30, 4 << 30]);
    let len = u32::try_from(data.len()).unwrap();
    let (issued, size) = ask(replies(&data));
    let query = DRM_XE_DEVICE_QUERY_MEM_REGIONS;
    assert_eq!(issued, [(query, 0), (query, len)]);
    assert_eq!(size, Ok(NonZeroU64::new(32 << 30)));
}

#[test]
fn a_device_without_vram_has_no_region() {
    assert_eq!(ask(replies(&mem_regions(&[]))).1, Ok(None));
}

#[test]
fn a_first_call_that_fails_means_a_device_without_the_query() {
    let (issued, size) = ask([answer(Err(Errno::EINVAL), 0)]);
    assert_eq!(issued, [(DRM_XE_DEVICE_QUERY_MEM_REGIONS, 0)]);
    assert_eq!(size, Err(RegionSizeError::NoQuery(Errno::EINVAL)));
}

#[test]
fn a_later_call_that_fails_fails_the_size() {
    let (issued, size) = ask([sized(8), answer(Err(Errno::EIO), 8)]);
    let query = DRM_XE_DEVICE_QUERY_MEM_REGIONS;
    assert_eq!(issued, [(query, 0), (query, 8)]);
    assert_eq!(size, Err(RegionSizeError::Failed(Errno::EIO)));
}

#[test]
fn a_session_that_runs_no_call_leaves_the_size_unknown() {
    let not_run = Err(RegionSizeError::NotRun);
    assert_eq!(ask([]).1, not_run);
    assert_eq!(ask([sized(8)]).1, not_run);
}

#[test]
fn a_reply_that_does_not_parse_leaves_the_size_unknown() {
    let malformed = Err(RegionSizeError::Malformed);
    let no_args = Called {
        result: Ok(Vec::new()),
        args: Vec::new(),
    };
    assert_eq!(ask([no_args]).1, malformed, "arguments of no query");
    assert_eq!(ask([sized(8), sized(8)]).1, malformed, "no data");
    assert_eq!(
        ask([sized(8), answer(Ok(vec![1, 2]), 8)]).1,
        malformed,
        "a segment that the list cuts"
    );
    let data = mem_regions(&[1 << 30]);
    assert_eq!(
        ask(replies(&data[..data.len() - 1])).1,
        malformed,
        "a region that the header counts and the data lacks"
    );
    assert_eq!(
        ask(replies(&mem_regions(&[u64::MAX]))).1,
        malformed,
        "VRAM that leaves no room for the region"
    );
}
