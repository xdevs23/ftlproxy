// SPDX-License-Identifier: GPL-3.0-only

use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, BinOp, Expr, ExprArray, ExprBinary, ExprIndex, Field, File, Ident, Item, ItemConst,
    ItemImpl, ItemStruct, ItemType, ItemUnion, LitInt, Stmt, Visibility, parse_quote,
};

const MIN_DIGITS_TO_SEPARATE: usize = 6;

pub(crate) fn satisfy_lints(file: &mut File) -> syn::Result<()> {
    let mut rewrite = Rewrite { error: None };
    rewrite.visit_file_mut(file);
    rewrite.error.map_or(Ok(()), Err)
}

struct Rewrite {
    error: Option<syn::Error>,
}

impl Rewrite {
    fn fail(&mut self, error: syn::Error) {
        match &mut self.error {
            Some(first) => first.combine(error),
            None => self.error = Some(error),
        }
    }
}

impl VisitMut for Rewrite {
    fn visit_file_mut(&mut self, file: &mut File) {
        file.items.retain(|item| !is_default_impl(item));
        visit_mut::visit_file_mut(self, file);
    }

    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        if item.ident == "_" {
            item.attrs
                .retain(|attribute| !attribute.path().is_ident("allow"));
            if let Expr::Block(block) = &mut *item.expr {
                for statement in &mut block.block.stmts {
                    match layout_assert(statement) {
                        Ok(assert) => *statement = assert,
                        Err(error) => self.fail(error),
                    }
                }
            }
        } else {
            document(&mut item.attrs, &item.vis, "constant", &item.ident);
        }
        visit_mut::visit_item_const_mut(self, item);
    }

    fn visit_item_struct_mut(&mut self, item: &mut ItemStruct) {
        document(&mut item.attrs, &item.vis, "struct", &item.ident);
        visit_mut::visit_item_struct_mut(self, item);
    }

    fn visit_item_union_mut(&mut self, item: &mut ItemUnion) {
        document(&mut item.attrs, &item.vis, "union", &item.ident);
        visit_mut::visit_item_union_mut(self, item);
    }

    fn visit_item_type_mut(&mut self, item: &mut ItemType) {
        document(&mut item.attrs, &item.vis, "type", &item.ident);
        visit_mut::visit_item_type_mut(self, item);
    }

    fn visit_field_mut(&mut self, field: &mut Field) {
        if let Some(name) = &field.ident {
            document(&mut field.attrs, &field.vis, "field", name);
        }
        visit_mut::visit_field_mut(self, field);
    }

    fn visit_lit_int_mut(&mut self, literal: &mut LitInt) {
        let digits = literal.base10_digits();
        if digits.len() >= MIN_DIGITS_TO_SEPARATE {
            let text = format!("{}{}", separated_by_thousands(digits), literal.suffix());
            *literal = LitInt::new(&text, literal.span());
        }
    }
}

fn is_default_impl(item: &Item) -> bool {
    matches!(
        item,
        Item::Impl(ItemImpl { trait_: Some((path, _)), .. })
            if path.segments.last().is_some_and(|segment| segment.ident == "Default")
    )
}

fn layout_assert(statement: &Stmt) -> syn::Result<Stmt> {
    let Stmt::Expr(Expr::Index(ExprIndex { expr, index, .. }), Some(_)) = statement else {
        return Err(syn::Error::new_spanned(statement, "not a layout check"));
    };
    let (
        Expr::Array(ExprArray { elems, .. }),
        Expr::Binary(ExprBinary {
            left,
            op: BinOp::Sub(_),
            right,
            ..
        }),
    ) = (&**expr, &**index)
    else {
        return Err(syn::Error::new_spanned(statement, "not a layout check"));
    };
    let [message] = elems.iter().collect::<Vec<_>>()[..] else {
        return Err(syn::Error::new_spanned(elems, "not one message"));
    };
    Ok(parse_quote!(assert!(#left == #right, #message);))
}

fn document(attributes: &mut Vec<Attribute>, visibility: &Visibility, kind: &str, name: &Ident) {
    let documented = attributes
        .iter()
        .any(|attribute| attribute.path().is_ident("doc"));
    if matches!(visibility, Visibility::Public(_)) && !documented {
        let text = format!(" The {kind} `{name}`.");
        attributes.push(parse_quote!(#[doc = #text]));
    }
}

fn separated_by_thousands(digits: &str) -> String {
    let mut separated = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            separated.push('_');
        }
        separated.push(digit);
    }
    separated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(code: &str) -> String {
        prettyplease::unparse(&syn::parse_file(code).unwrap())
    }

    fn rewritten(code: &str) -> String {
        let mut file = syn::parse_file(code).unwrap();
        satisfy_lints(&mut file).unwrap();
        prettyplease::unparse(&file)
    }

    #[test]
    fn a_layout_check_becomes_an_assert_without_the_allowance_of_its_lints() {
        let code = r#"
            #[allow(clippy::unnecessary_operation, clippy::identity_op)]
            const _: () = {
                ["Size of S"][::core::mem::size_of::<S>() - 8usize];
                ["Offset of field: S::a"][::core::mem::offset_of!(S, a) - 0usize];
            };
        "#;
        let expected = r#"
            const _: () = {
                assert!(::core::mem::size_of::<S>() == 8usize, "Size of S");
                assert!(::core::mem::offset_of!(S, a) == 0usize, "Offset of field: S::a");
            };
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn a_statement_that_is_no_layout_check_fails() {
        let mut file = syn::parse_file("const _: () = { let a = 1; };").unwrap();
        let error = satisfy_lints(&mut file).unwrap_err();
        assert_eq!(error.to_string(), "not a layout check");
    }

    #[test]
    fn a_literal_of_more_than_five_digits_has_separators() {
        let code = "const A: u32 = 3223872576; const B: u32 = 65535; const C: u64 = 100000u64;";
        let expected =
            "const A: u32 = 3_223_872_576; const B: u32 = 65535; const C: u64 = 100_000u64;";
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn a_public_item_without_documentation_says_what_it_is() {
        let code = r"
            /// Documented.
            pub struct A { pub documented: u32, /** Own text. */ pub b: u32, c: u32 }
            pub const D: u32 = 1;
            pub type E = A;
        ";
        let expected = r#"
            /// Documented.
            pub struct A {
                #[doc = " The field `documented`."]
                pub documented: u32,
                /** Own text. */ pub b: u32,
                c: u32,
            }
            #[doc = " The constant `D`."]
            pub const D: u32 = 1;
            #[doc = " The type `E`."]
            pub type E = A;
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn an_impl_of_default_is_removed_and_a_derive_of_it_stays() {
        let code = r"
            #[derive(Default)]
            pub struct A;
            impl Default for B { fn default() -> Self { Self } }
            impl Clone for B { fn clone(&self) -> Self { Self } }
        ";
        let expected = r#"
            #[derive(Default)]
            #[doc = " The struct `A`."]
            pub struct A;
            impl Clone for B { fn clone(&self) -> Self { Self } }
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }
}
