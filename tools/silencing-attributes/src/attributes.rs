// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use proc_macro2::{Delimiter, Ident, TokenStream, TokenTree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SilencingLevel {
    Allow,
    Expect,
    Warn,
}

impl SilencingLevel {
    const ALL: [Self; 3] = [Self::Allow, Self::Expect, Self::Warn];

    fn attribute(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Expect => "expect",
            Self::Warn => "warn",
        }
    }

    fn of(name: &Ident) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|level| name == level.attribute())
    }
}

impl fmt::Display for SilencingLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.attribute())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Silenced {
    Lints {
        level: SilencingLevel,
        lints: String,
    },
    Formatting,
}

impl fmt::Display for Silenced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Silenced::Lints { level, lints } => write!(f, "#[{level}({lints})] silences a lint"),
            Silenced::Formatting => f.write_str("#[rustfmt::skip] silences the formatter"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SilencingAttribute {
    pub(crate) silenced: Silenced,
    pub(crate) line: usize,
}

pub(crate) fn find_silencing_attributes(tokens: TokenStream) -> Vec<SilencingAttribute> {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    trees
        .iter()
        .enumerate()
        .flat_map(|(index, tree)| {
            let TokenTree::Group(group) = tree else {
                return Vec::new();
            };
            let mut found =
                if group.delimiter() == Delimiter::Bracket && starts_attribute(&trees[..index]) {
                    silencing_attributes_of(group.stream())
                } else {
                    Vec::new()
                };
            found.extend(find_silencing_attributes(group.stream()));
            found
        })
        .collect()
}

fn starts_attribute(before: &[TokenTree]) -> bool {
    match before {
        [.., last] if is_punct(last, '#') => true,
        [.., hash, bang] => is_punct(hash, '#') && is_punct(bang, '!'),
        _ => false,
    }
}

fn silencing_attributes_of(content: TokenStream) -> Vec<SilencingAttribute> {
    let trees: Vec<TokenTree> = content.into_iter().collect();
    let silenced = match trees.as_slice() {
        [TokenTree::Ident(name), TokenTree::Group(arguments), ..] if name == "cfg_attr" => {
            let arguments: Vec<TokenTree> = arguments.stream().into_iter().collect();
            return arguments
                .split(|tree| is_punct(tree, ','))
                .skip(1)
                .flat_map(|attribute| silencing_attributes_of(attribute.iter().cloned().collect()))
                .collect();
        }
        [TokenTree::Ident(name), TokenTree::Group(arguments), ..] => {
            SilencingLevel::of(name).map(|level| Silenced::Lints {
                level,
                lints: arguments.stream().to_string(),
            })
        }
        [
            TokenTree::Ident(tool),
            first,
            second,
            TokenTree::Ident(skip),
            ..,
        ] if tool == "rustfmt"
            && is_punct(first, ':')
            && is_punct(second, ':')
            && skip == "skip" =>
        {
            Some(Silenced::Formatting)
        }
        _ => None,
    };
    let line = trees.first().map(|first| first.span().start().line);
    silenced
        .zip(line)
        .map(|(silenced, line)| SilencingAttribute { silenced, line })
        .into_iter()
        .collect()
}

fn is_punct(tree: &TokenTree, character: char) -> bool {
    matches!(tree, TokenTree::Punct(punct) if punct.as_char() == character)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(code: &str) -> Vec<(SilencingLevel, String, usize)> {
        find_silencing_attributes(code.parse().unwrap())
            .into_iter()
            .map(|attribute| match attribute.silenced {
                Silenced::Lints { level, lints } => (level, lints, attribute.line),
                Silenced::Formatting => panic!("a formatter skip at line {}", attribute.line),
            })
            .collect()
    }

    fn formatter_skips(code: &str) -> Vec<usize> {
        find_silencing_attributes(code.parse().unwrap())
            .into_iter()
            .filter(|attribute| attribute.silenced == Silenced::Formatting)
            .map(|attribute| attribute.line)
            .collect()
    }

    #[test]
    fn outer_and_inner_attributes_of_each_silencing_level_are_found() {
        let code = "#![expect(improper_ctypes)]\n\
                    #[allow(dead_code)]\n\
                    fn f() {\n\
                        #[warn(clippy::pedantic)]\n\
                        let x = 1;\n\
                    }";
        assert_eq!(
            found(code),
            [
                (SilencingLevel::Expect, "improper_ctypes".to_owned(), 1),
                (SilencingLevel::Allow, "dead_code".to_owned(), 2),
                (SilencingLevel::Warn, "clippy :: pedantic".to_owned(), 4),
            ]
        );
    }

    #[test]
    fn an_attribute_inside_cfg_attr_and_in_a_macro_body_is_found() {
        let code = "#[cfg_attr(test, derive(Debug), cfg_attr(unix, allow(unused)))]\n\
                    struct S;\n\
                    quote! { #[expect(missing_docs)] pub fn g() {} }";
        assert_eq!(
            found(code),
            [
                (SilencingLevel::Allow, "unused".to_owned(), 1),
                (SilencingLevel::Expect, "missing_docs".to_owned(), 3),
            ]
        );
    }

    #[test]
    fn an_attribute_that_denies_or_documents_and_the_text_of_a_string_are_not_found() {
        let code = "#![forbid(unsafe_code)]\n\
                    /// Allows nothing.\n\
                    #[deny(warnings)]\n\
                    const RULE: &str = \"#[allow(dead_code)]\";\n\
                    const INDEX: usize = [1][0];";
        assert_eq!(found(code), []);
    }

    #[test]
    fn a_skip_of_the_formatter_in_each_form_is_found_and_a_skip_of_another_tool_is_not() {
        let code = "#[rustfmt::skip]\n\
                    const TABLE: [u8; 2] = [1, 2];\n\
                    #![rustfmt::skip::macros(vec)]\n\
                    #[cfg_attr(unix, rustfmt::skip)]\n\
                    fn f() {}\n\
                    #[other::skip]\n\
                    fn g() {}";
        assert_eq!(formatter_skips(code), [1, 3, 4]);
    }
}
