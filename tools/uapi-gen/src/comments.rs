// SPDX-License-Identifier: GPL-3.0-only

use bindgen::callbacks::ParseCallbacks;

#[derive(Debug)]
pub(crate) struct TextBlockComments;

const KERNEL_TAB_WIDTH: usize = 8;

impl ParseCallbacks for TextBlockComments {
    fn process_comment(&self, comment: &str) -> Option<String> {
        let fence = fence_longer_than_every_backtick_run(comment);
        let comment = comment.replace('\t', &" ".repeat(KERNEL_TAB_WIDTH));
        Some(format!("{fence}text\n{comment}\n{fence}"))
    }
}

fn fence_longer_than_every_backtick_run(text: &str) -> String {
    const MINIMUM_FENCE: usize = 3;
    let longest_run = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    "`".repeat((longest_run + 1).max(MINIMUM_FENCE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_becomes_a_text_block_without_tabs() {
        let block = TextBlockComments.process_comment("@flags: one\n\ttwo");
        assert_eq!(
            block.as_deref(),
            Some("```text\n@flags: one\n        two\n```")
        );
    }

    #[test]
    fn the_fence_is_longer_than_every_run_of_backticks_in_the_comment() {
        let block = TextBlockComments.process_comment("a ```` b ` c");
        assert_eq!(block.as_deref(), Some("`````text\na ```` b ` c\n`````"));
    }
}
