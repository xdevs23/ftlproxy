// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_render_nodes::RenderNodeUnchosen;

pub(super) fn next_step_to_choose(unchosen: &RenderNodeUnchosen) -> &'static str {
    match unchosen {
        RenderNodeUnchosen::Unlisted { .. } => {
            "check that the user of the check may read the directory shown in the error and the entries of /sys/dev/char"
        }
        RenderNodeUnchosen::NoNode(_) => {
            "check that the kernel driver for the GPU is loaded, or run the check without a GPU with --executor emulated:tests/snapshots/small-vram.json"
        }
        RenderNodeUnchosen::SeveralNodes(_) => {
            "run the check again with --executor node:<render node>, using one of them"
        }
    }
}
