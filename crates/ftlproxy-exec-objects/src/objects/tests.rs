// SPDX-License-Identifier: GPL-3.0-only

use super::{BLOCK, SHADOW_CHUNK, Shadow};

fn chunks(shadow: &Shadow) -> Vec<bool> {
    shadow.0.iter().map(Option::is_some).collect()
}

#[test]
fn a_shadow_has_only_the_chunks_that_are_not_all_zeros() {
    let mut shadow = Shadow::default();
    shadow.remember(3 * SHADOW_CHUNK, &[0; 8]).unwrap();
    assert_eq!(chunks(&shadow), Vec::<bool>::new(), "zeros take no chunk");
    shadow.remember(SHADOW_CHUNK - 2, &[1; 4]).unwrap();
    assert_eq!(chunks(&shadow), [true, true]);
    assert_eq!(
        shadow.shadow_bytes(SHADOW_CHUNK - 4..SHADOW_CHUNK),
        [0, 0, 1, 1]
    );
    assert_eq!(
        shadow.shadow_bytes(5 * SHADOW_CHUNK..5 * SHADOW_CHUNK + 2),
        [0, 0]
    );
    shadow.remember(SHADOW_CHUNK - 2, &[0; 2]).unwrap();
    assert_eq!(chunks(&shadow), [false, true], "a chunk of zeros goes");
}

#[test]
fn the_runs_that_differ_are_whole_blocks_that_join_across_chunks() {
    let mut shadow = Shadow::default();
    shadow.remember(0, &[5; 2 * SHADOW_CHUNK]).unwrap();
    let mut now = vec![5; 2 * SHADOW_CHUNK];
    (
        now[SHADOW_CHUNK - 1],
        now[SHADOW_CHUNK + 20],
        now[2 * SHADOW_CHUNK - 1],
    ) = (0, 0, 0);
    let runs = [
        SHADOW_CHUNK - BLOCK..SHADOW_CHUNK + BLOCK,
        2 * SHADOW_CHUNK - BLOCK..2 * SHADOW_CHUNK,
    ];
    assert_eq!(shadow.differing(0, &now), Ok(runs.to_vec()));
    assert_eq!(
        shadow.differing(SHADOW_CHUNK + 10, &now[SHADOW_CHUNK + 10..]),
        Ok(vec![
            SHADOW_CHUNK + 10..SHADOW_CHUNK + BLOCK,
            2 * SHADOW_CHUNK - BLOCK..2 * SHADOW_CHUNK
        ]),
        "a run starts at the start of the bytes"
    );
    assert_eq!(shadow.differing(0, &[5; 2 * SHADOW_CHUNK]), Ok(Vec::new()));
}
