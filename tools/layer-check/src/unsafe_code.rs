// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::module_tree::read_module_tree;
use crate::sources::Error;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MissingForbid {
    pub(crate) crate_name: String,
    pub(crate) root: PathBuf,
}

pub(crate) fn find_missing_forbids(
    crate_name: &str,
    roots: &[PathBuf],
    read: &mut impl FnMut(&Path) -> Result<Option<String>, Error>,
) -> Result<Vec<MissingForbid>, Error> {
    let mut missing = Vec::new();
    for root in roots {
        let tree = read_module_tree(root, read)?;
        let forbids = tree
            .first()
            .is_some_and(|root| forbids_unsafe_code(root.clone()));
        if !forbids
            && !tree
                .iter()
                .any(|file| may_contain_unsafe_code(file.clone()))
        {
            missing.push(MissingForbid {
                crate_name: crate_name.to_owned(),
                root: root.clone(),
            });
        }
    }
    Ok(missing)
}

fn may_contain_unsafe_code(tokens: TokenStream) -> bool {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    trees.iter().enumerate().any(|(index, tree)| match tree {
        TokenTree::Ident(word) => {
            word == "unsafe"
                || (word == "include"
                    && matches!(trees.get(index + 1), Some(TokenTree::Punct(next)) if next.as_char() == '!'))
        }
        TokenTree::Group(group) => may_contain_unsafe_code(group.stream()),
        _ => false,
    })
}

fn forbids_unsafe_code(root: TokenStream) -> bool {
    let trees: Vec<TokenTree> = root.into_iter().collect();
    trees.windows(3).any(|window| match window {
        [
            TokenTree::Punct(hash),
            TokenTree::Punct(bang),
            TokenTree::Group(attribute),
        ] => {
            hash.as_char() == '#'
                && bang.as_char() == '!'
                && attribute.delimiter() == Delimiter::Bracket
                && is_forbid_of_unsafe_code(attribute.stream())
        }
        _ => false,
    })
}

fn is_forbid_of_unsafe_code(attribute: TokenStream) -> bool {
    let mut trees = attribute.into_iter();
    match (trees.next(), trees.next()) {
        (Some(TokenTree::Ident(level)), Some(TokenTree::Group(lints))) => {
            level == "forbid"
                && lints
                    .stream()
                    .into_iter()
                    .any(|lint| matches!(lint, TokenTree::Ident(name) if name == "unsafe_code"))
        }
        _ => false,
    }
}
