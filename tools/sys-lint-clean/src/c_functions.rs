// SPDX-License-Identifier: GPL-3.0-only

use quote::{ToTokens, quote};
use syn::{
    File, FnArg, ForeignItem, ForeignItemFn, Item, PatType, PointerMutability, ReturnType, Type,
    parse_quote,
};

pub(crate) fn with_c_functions(file: &mut File) {
    let mut functions = Vec::new();
    for item in &mut file.items {
        if let Item::ForeignMod(block) = item {
            block.items.retain(|declaration| match declaration {
                ForeignItem::Fn(function) => {
                    functions.push(function.clone());
                    false
                }
                _ => true,
            });
        }
    }
    file.items
        .retain(|item| !matches!(item, Item::ForeignMod(block) if block.items.is_empty()));
    if !functions.is_empty() {
        let entries = functions.iter().map(entry);
        file.items.push(parse_quote!(c_functions! { #(#entries)* }));
    }
}

fn entry(function: &ForeignItemFn) -> impl ToTokens {
    let attributes = &function.attrs;
    let name = &function.sig.ident;
    let arguments = function.sig.inputs.iter().map(|argument| match argument {
        FnArg::Typed(PatType { pat, ty, .. }) => {
            let untyped = untyped_pointer(ty).into_iter();
            quote!(#pat: #ty #(=> #untyped)*)
        }
        FnArg::Receiver(receiver) => receiver.to_token_stream(),
    });
    let output = match &function.sig.output {
        ReturnType::Default => quote!(),
        ReturnType::Type(_, ty) => {
            let untyped = untyped_pointer(ty).into_iter();
            quote!(-> #ty #(=> #untyped)*)
        }
    };
    quote!(#(#attributes)* fn #name(#(#arguments),*) #output;)
}

fn untyped_pointer(ty: &Type) -> Option<Type> {
    let Type::Ptr(pointer) = ty else {
        return None;
    };
    Some(match pointer.mutability {
        PointerMutability::Mut(_) => parse_quote!(*mut kernel::ffi::c_void),
        PointerMutability::Const(_) => parse_quote!(*const kernel::ffi::c_void),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(code: &str) -> String {
        let mut file = syn::parse_file(code).unwrap();
        with_c_functions(&mut file);
        file.into_token_stream().to_string()
    }

    fn parsed(code: &str) -> String {
        syn::parse_file(code)
            .unwrap()
            .into_token_stream()
            .to_string()
    }

    #[test]
    fn each_pointer_of_a_function_has_its_untyped_pointer_beside_it() {
        let code = r#"
            pub(crate) const A: u32 = 1;
            unsafe extern "C" { pub(crate) fn free(page: *mut page, order: c_uint); }
            unsafe extern "C" { pub(crate) fn fops() -> *const file_operations; }
            unsafe extern "C" { pub(crate) fn barrier(); }
        "#;
        let expected = r"
            pub(crate) const A: u32 = 1;
            c_functions! {
                fn free(page: *mut page => *mut kernel::ffi::c_void, order: c_uint);
                fn fops() -> *const file_operations => *const kernel::ffi::c_void;
                fn barrier();
            }
        ";
        assert_eq!(rewritten(code), parsed(expected));
    }

    #[test]
    fn a_declaration_of_another_item_than_a_function_is_left_in_its_block() {
        let code = r#"unsafe extern "C" { pub(crate) static COUNT: u32; }"#;
        assert_eq!(rewritten(code), parsed(code));
    }
}
