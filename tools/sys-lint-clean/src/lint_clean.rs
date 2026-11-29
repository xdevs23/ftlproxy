// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use syn::visit_mut::{self, VisitMut};
use syn::{File, Ident, Item, Type, TypePath, Visibility, parse_quote};

pub(crate) fn satisfy_lints(file: &mut File) {
    let mut aliases = HashMap::new();
    for item in std::mem::take(&mut file.items) {
        match item {
            Item::Type(alias) => {
                let _no_alias_of_this_name_before = aliases.insert(alias.ident, *alias.ty);
            }
            other => file.items.push(other),
        }
    }
    CrateVisibleWithoutAliases { aliases }.visit_file_mut(file);
}

struct CrateVisibleWithoutAliases {
    aliases: HashMap<Ident, Type>,
}

impl VisitMut for CrateVisibleWithoutAliases {
    fn visit_visibility_mut(&mut self, visibility: &mut Visibility) {
        if matches!(visibility, Visibility::Public(_)) {
            *visibility = parse_quote!(pub(crate));
        }
    }

    fn visit_type_mut(&mut self, ty: &mut Type) {
        while let Some(aliased) = self.resolve_alias(ty) {
            *ty = aliased.clone();
        }
        visit_mut::visit_type_mut(self, ty);
    }
}

impl CrateVisibleWithoutAliases {
    fn resolve_alias<'a>(&'a self, ty: &Type) -> Option<&'a Type> {
        let Type::Path(TypePath {
            qself: None, path, ..
        }) = ty
        else {
            return None;
        };
        self.aliases.get(path.get_ident()?)
    }
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;

    use super::*;

    fn parsed(code: &str) -> String {
        syn::parse_file(code)
            .unwrap()
            .into_token_stream()
            .to_string()
    }

    fn rewritten(code: &str) -> String {
        let mut file = syn::parse_file(code).unwrap();
        satisfy_lints(&mut file);
        file.into_token_stream().to_string()
    }

    #[test]
    fn a_public_item_and_its_fields_are_visible_in_the_crate_only() {
        let code = r#"
            pub const A: u32 = 1;
            pub struct B { pub b: u32, c: u32 }
            unsafe extern "C" { pub fn d(b: *mut B); }
        "#;
        let expected = r#"
            pub(crate) const A: u32 = 1;
            pub(crate) struct B { pub(crate) b: u32, c: u32 }
            unsafe extern "C" { pub(crate) fn d(b: *mut B); }
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn an_alias_is_replaced_by_the_type_it_stands_for_also_through_another_alias() {
        let code = r#"
            pub type callback_t = Option<unsafe extern "C" fn(arg1: *mut queue)>;
            pub type handler_t = callback_t;
            pub struct info { pub callback: callback_t }
            unsafe extern "C" { pub fn add(handler: handler_t, data: *mut kernel::callback_t); }
        "#;
        let expected = r#"
            pub(crate) struct info { pub(crate) callback: Option<unsafe extern "C" fn(arg1: *mut queue)> }
            unsafe extern "C" {
                pub(crate) fn add(
                    handler: Option<unsafe extern "C" fn(arg1: *mut queue)>,
                    data: *mut kernel::callback_t
                );
            }
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }
}
