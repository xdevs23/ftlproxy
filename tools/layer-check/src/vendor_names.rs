// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::layers::Layer;
use crate::sources::SourceFile;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VendorMention {
    pub(crate) found_in: FoundIn,
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) vendor: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FoundIn {
    Crate { name: String, layer: Layer },
    Directory(PathBuf),
}

pub(crate) fn find_mentions(
    found_in: &FoundIn,
    files: &[SourceFile],
    vendors: &BTreeSet<&str>,
) -> Vec<VendorMention> {
    files
        .iter()
        .flat_map(|file| {
            file.text.lines().zip(1..).flat_map(move |(text, line)| {
                vendors
                    .iter()
                    .filter(move |vendor| names_vendor(text, vendor))
                    .map(move |vendor| VendorMention {
                        found_in: found_in.clone(),
                        path: file.path.clone(),
                        line,
                        vendor: (*vendor).to_owned(),
                    })
            })
        })
        .collect()
}

fn names_vendor(text: &str, vendor: &str) -> bool {
    words(text).any(|word| {
        word.split_at_checked(vendor.len())
            .is_some_and(|(name, generation)| {
                name.eq_ignore_ascii_case(vendor)
                    && generation.bytes().all(|byte| byte.is_ascii_digit())
            })
    })
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .flat_map(split_camel_case)
}

fn split_camel_case(run: &str) -> Vec<&str> {
    let bytes = run.as_bytes();
    let starts_word = |index: usize| {
        let next_is_lower = bytes.get(index + 1).is_some_and(u8::is_ascii_lowercase);
        bytes[index].is_ascii_uppercase()
            && (!bytes[index - 1].is_ascii_uppercase() || next_is_lower)
    };
    let mut cuts = vec![0];
    cuts.extend((1..bytes.len()).filter(|&index| starts_word(index)));
    cuts.push(bytes.len());
    cuts.windows(2).map(|cut| &run[cut[0]..cut[1]]).collect()
}
