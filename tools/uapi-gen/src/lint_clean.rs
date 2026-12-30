// SPDX-License-Identifier: GPL-3.0-only

use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, BinOp, Expr, ExprArray, ExprBinary, ExprIndex, Field, Fields, FieldsNamed, File,
    Ident, Item, ItemConst, ItemImpl, ItemStruct, ItemType, ItemUnion, LitInt, Path, Stmt, Token,
    Visibility, parse_quote,
};

use crate::names::snake_case;

const MIN_DIGITS_TO_SEPARATE: usize = 6;

pub(crate) fn satisfy_lints(file: &mut File) -> syn::Result<()> {
    let mut rewrite = Rewrite {
        error: None,
        renamed_fields: Vec::new(),
        taken_consts: Vec::new(),
    };
    rewrite.visit_file_mut(file);
    rewrite.error.map_or(Ok(()), Err)
}

struct Rewrite {
    error: Option<syn::Error>,
    renamed_fields: Vec<((String, String), Ident)>,
    taken_consts: Vec<String>,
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
        self.taken_consts = file
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Const(constant) if constant.ident != "_" => Some(constant.ident.to_string()),
                _ => None,
            })
            .collect();
        visit_mut::visit_file_mut(self, file);
    }

    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        if item.ident == "_" {
            item.attrs
                .retain(|attribute| !attribute.path().is_ident("allow"));
            if let Expr::Block(block) = &mut *item.expr {
                for statement in &mut block.block.stmts {
                    match layout_assert(statement, &self.renamed_fields) {
                        Ok(assert) => *statement = assert,
                        Err(error) => self.fail(error),
                    }
                }
            }
        } else {
            let original = item.ident.to_string();
            let mut name = if original.chars().any(char::is_lowercase) {
                snake_case(&original).to_uppercase()
            } else {
                original.clone()
            };
            if matches!(item.vis, Visibility::Public(_)) && name.starts_with('_') {
                let mut candidate = strip_leading_underscores(&name).to_uppercase();
                while syn::parse_str::<Ident>(&candidate).is_err()
                    || self.taken_consts.contains(&candidate)
                {
                    candidate.push('_');
                }
                self.taken_consts.push(candidate.clone());
                name = candidate;
            }
            if name != original {
                item.ident = Ident::new(&name, item.ident.span());
            }
            document(&mut item.attrs, &item.vis, "constant", &item.ident);
        }
        visit_mut::visit_item_const_mut(self, item);
    }

    fn visit_item_struct_mut(&mut self, item: &mut ItemStruct) {
        document(&mut item.attrs, &item.vis, "struct", &item.ident);
        if let Fields::Named(named) = &mut item.fields {
            rename_underscore_fields(&item.ident, named, &mut self.renamed_fields);
        }
        visit_mut::visit_item_struct_mut(self, item);
    }

    fn visit_item_union_mut(&mut self, item: &mut ItemUnion) {
        document(&mut item.attrs, &item.vis, "union", &item.ident);
        rename_underscore_fields(&item.ident, &mut item.fields, &mut self.renamed_fields);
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

fn layout_assert(
    statement: &Stmt,
    renamed_fields: &[((String, String), Ident)],
) -> syn::Result<Stmt> {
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
    let mut left = (**left).clone();
    rewrite_offset_of(&mut left, renamed_fields);
    Ok(parse_quote!(assert!(#left == #right, #message);))
}

struct OffsetOfArgs {
    ty: Path,
    _comma: Token![,],
    field: Ident,
}

impl Parse for OffsetOfArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        Ok(Self {
            ty: input.parse()?,
            _comma: input.parse()?,
            field: input.parse()?,
        })
    }
}

fn rewrite_offset_of(expr: &mut Expr, renamed_fields: &[((String, String), Ident)]) {
    let Expr::Macro(expr_macro) = expr else {
        return;
    };
    if expr_macro
        .mac
        .path
        .segments
        .last()
        .is_none_or(|segment| segment.ident != "offset_of")
    {
        return;
    }
    let Ok(args) = syn::parse2::<OffsetOfArgs>(expr_macro.mac.tokens.clone()) else {
        return;
    };
    let Some(ty_name) = args
        .ty
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
    else {
        return;
    };
    let field_name = args.field.to_string();
    if let Some((_, new_field)) = renamed_fields
        .iter()
        .find(|((ty, field), _)| *ty == ty_name && *field == field_name)
    {
        let ty = args.ty;
        expr_macro.mac.tokens = quote!(#ty, #new_field);
    }
}

fn rename_underscore_fields(
    type_name: &Ident,
    fields: &mut FieldsNamed,
    renamed_fields: &mut Vec<((String, String), Ident)>,
) {
    let mut taken: Vec<String> = fields
        .named
        .iter()
        .filter_map(|field| field.ident.as_ref().map(ToString::to_string))
        .collect();
    for field in &mut fields.named {
        if !matches!(field.vis, Visibility::Public(_)) {
            continue;
        }
        let Some(ident) = &mut field.ident else {
            continue;
        };
        let old = ident.to_string();
        if !old.starts_with('_') {
            continue;
        }
        let mut candidate = strip_leading_underscores(&old);
        while syn::parse_str::<Ident>(&candidate).is_err() || taken.contains(&candidate) {
            candidate.push('_');
        }
        taken.push(candidate.clone());
        let new_ident = Ident::new(&candidate, ident.span());
        renamed_fields.push(((type_name.to_string(), old), new_ident.clone()));
        *ident = new_ident;
    }
}

fn strip_leading_underscores(name: &str) -> String {
    let stripped = name.trim_start_matches('_');
    if stripped.is_empty() || stripped.starts_with(|ch: char| ch.is_ascii_digit()) {
        format!("field_{stripped}")
    } else {
        stripped.to_owned()
    }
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

    #[test]
    fn mixed_case_constants_are_renamed_to_upper_snake_case() {
        let code = "pub const SampleSurfaceLayoutBlockLinear: u32 = 0; pub const SampleY8___U8V8: u32 = 1; pub const ALREADY_UPPER: u32 = 2;";
        let expected = r#"
            #[doc = " The constant `SAMPLE_SURFACE_LAYOUT_BLOCK_LINEAR`."]
            pub const SAMPLE_SURFACE_LAYOUT_BLOCK_LINEAR: u32 = 0;
            #[doc = " The constant `SAMPLE_Y8___U8_V8`."]
            pub const SAMPLE_Y8___U8_V8: u32 = 1;
            #[doc = " The constant `ALREADY_UPPER`."]
            pub const ALREADY_UPPER: u32 = 2;
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn public_underscore_constants_strip_leading_underscores_without_colliding() {
        let code = "pub const _IOC_READ: u32 = 2; pub const _FOO: u32 = 1; pub const FOO: u32 = 2;";
        let expected = r#"
            #[doc = " The constant `IOC_READ`."]
            pub const IOC_READ: u32 = 2;
            #[doc = " The constant `FOO_`."]
            pub const FOO_: u32 = 1;
            #[doc = " The constant `FOO`."]
            pub const FOO: u32 = 2;
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn public_underscore_fields_are_renamed_with_their_offset_checks() {
        let code = r#"
            pub struct S { pub _pad: u32, pub pad: u32, pub __bindgen_padding_0: [u8; 4] }
            #[allow(clippy::unnecessary_operation, clippy::identity_op)]
            const _: () = {
                ["Offset of field: S::_pad"][::core::mem::offset_of!(S, _pad) - 0usize];
            };
        "#;
        let expected = r#"
            #[doc = " The struct `S`."]
            pub struct S {
                #[doc = " The field `pad_`."]
                pub pad_: u32,
                #[doc = " The field `pad`."]
                pub pad: u32,
                #[doc = " The field `bindgen_padding_0`."]
                pub bindgen_padding_0: [u8; 4],
            }
            const _: () = {
                assert!(::core::mem::offset_of!(S, pad_) == 0usize, "Offset of field: S::_pad");
            };
        "#;
        assert_eq!(rewritten(code), parsed(expected));
    }
}
