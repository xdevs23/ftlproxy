// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::Path;
use std::{fmt, fs};

use bindgen::callbacks::{
    DeriveInfo, EnumVariantValue, FieldInfo, ItemInfo, ItemKind, ParseCallbacks, TypeKind,
};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};
use serde::Deserialize;
use syn::{
    Abi, Expr, ExprLit, File, FnArg, ForeignItem, Item, ItemForeignMod, Lit, LitStr, Meta,
    MetaNameValue, Pat, Type, parse_quote,
};

use crate::error::GenerateError;
use crate::names::{snake_case, upper_camel_case};
use crate::search::HeaderSearch;
use crate::{header_bindings, write_bindings};

const HEADER: &str = "level_zero/ze_api.h";
const LEVELZERO_FILE: &str = "levelzero.rs";

const RESULT_ENUM: &str = "_ze_result_t";
const RESULT: &str = "ze_result_t";
const KNOWN_RESULT: &str = "ZeKnownResult";
const RESULT_PREFIX: &str = "ZE_RESULT_";

const VERBATIM_SYMBOL: char = '\u{1}';

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    functions: Vec<String>,
    enums: Vec<String>,
}

impl Selection {
    pub(crate) fn read(path: &Path) -> Result<Self, GenerateError> {
        let text = fs::read_to_string(path).map_err(|source| GenerateError::ReadFile {
            path: path.to_owned(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| GenerateError::Selection {
            path: path.to_owned(),
            source,
        })
    }
}

pub(crate) fn generate_levelzero(
    search: &HeaderSearch,
    selection: &Selection,
    out: &Path,
) -> Result<(), GenerateError> {
    let builder = header_bindings(search, HEADER)?
        .allowlist_type(RESULT_ENUM)
        .rustified_enum(RESULT_ENUM)
        .blocklist_type(RESULT)
        .parse_callbacks(Box::new(LevelZeroItems))
        .formatter(bindgen::Formatter::None);
    let builder = selection
        .functions
        .iter()
        .fold(builder, bindgen::Builder::allowlist_function);
    let builder = selection
        .enums
        .iter()
        .fold(builder, bindgen::Builder::allowlist_type);
    write_bindings(builder, HEADER, out, LEVELZERO_FILE, |generated| {
        with_loaded_functions(generated).map_err(GenerateError::from)
    })
}

#[derive(Debug)]
struct LevelZeroItems;

impl ParseCallbacks for LevelZeroItems {
    fn item_name(&self, item: ItemInfo) -> Option<String> {
        rust_name(item.kind, item.name)
    }

    fn enum_variant_name(
        &self,
        enum_name: Option<&str>,
        enumerator: &str,
        _value: EnumVariantValue,
    ) -> Option<String> {
        let enum_name = enum_name?.strip_prefix("enum ")?;
        let variant = enumerator.strip_prefix(RESULT_PREFIX)?;
        (enum_name == RESULT_ENUM).then(|| upper_camel_case(variant))
    }

    fn field_name(&self, field: FieldInfo) -> Option<String> {
        Some(snake_case(field.field_name))
    }

    fn add_derives(&self, info: &DeriveInfo) -> Vec<String> {
        let derives: &[&str] = match info.kind {
            TypeKind::Struct => &["zerocopy::FromZeros"],
            TypeKind::Enum => &["zerocopy::TryFromBytes", "zerocopy::Immutable"],
            TypeKind::Union => &[],
        };
        derives.iter().map(|&derive| derive.to_owned()).collect()
    }
}

fn rust_name(kind: ItemKind, name: &str) -> Option<String> {
    match kind {
        ItemKind::Type if name == RESULT_ENUM => Some(KNOWN_RESULT.to_owned()),
        ItemKind::Type => Some(type_name(name)),
        ItemKind::Function => Some(snake_case(name)),
        _ => None,
    }
}

fn type_name(name: &str) -> String {
    let name = name.strip_suffix("_t").unwrap_or(name);
    let name = name
        .strip_prefix('_')
        .map_or(name, |tag| tag.strip_suffix("_handle").unwrap_or(tag));
    upper_camel_case(name)
}

fn with_loaded_functions(file: &mut File) -> Result<(), LevelZeroError> {
    let mut entries = Vec::new();
    let mut items = Vec::with_capacity(file.items.len());
    for item in file.items.drain(..) {
        match item {
            Item::ForeignMod(block) => entries.extend(table_entries(block)?),
            item => items.push(item),
        }
    }
    items.push(result_type(&items)?);
    items.push(parse_quote!(loaded_functions! { #(#entries)* }));
    file.items = items;
    Ok(())
}

fn table_entries(block: ItemForeignMod) -> Result<Vec<TokenStream>, LevelZeroError> {
    let abi = block.abi;
    block
        .items
        .into_iter()
        .map(|item| table_entry(&abi, item))
        .collect()
}

fn table_entry(abi: &Abi, item: ForeignItem) -> Result<TokenStream, LevelZeroError> {
    let ForeignItem::Fn(function) = item else {
        return Err(LevelZeroError::NotAFunction {
            item: item.to_token_stream().to_string(),
        });
    };
    let signature = function.sig;
    let name = signature.ident;
    if signature.variadic.is_some() {
        return Err(LevelZeroError::Variadic {
            function: name.to_string(),
        });
    }
    let (link_names, documentation): (Vec<_>, Vec<_>) = function
        .attrs
        .into_iter()
        .partition(|attribute| attribute.path().is_ident("link_name"));
    let symbol = match link_names.first() {
        Some(link_name) => link_name_value(&name, &link_name.meta)?,
        None => LitStr::new(&name.to_string(), name.span()),
    };
    let arguments = signature
        .inputs
        .iter()
        .map(|argument| snake_case_argument(&name, argument))
        .collect::<Result<Vec<_>, _>>()?;
    let arguments_type = format_ident!("{}Arguments", upper_camel_case(&name.to_string()));
    let output = signature.output;
    Ok(quote! {
        #(#documentation)*
        #name(#arguments_type) = #symbol: unsafe #abi fn(#(#arguments),*) #output;
    })
}

fn link_name_value(function: &Ident, meta: &Meta) -> Result<LitStr, LevelZeroError> {
    let Meta::NameValue(MetaNameValue {
        value: Expr::Lit(ExprLit {
            lit: Lit::Str(link_name),
            ..
        }),
        ..
    }) = meta
    else {
        return Err(LevelZeroError::LinkNameNotAString {
            function: function.to_string(),
        });
    };
    let value = link_name.value();
    let symbol =
        value
            .strip_prefix(VERBATIM_SYMBOL)
            .ok_or_else(|| LevelZeroError::LinkNameNotVerbatim {
                function: function.to_string(),
                link_name: value.clone(),
            })?;
    Ok(LitStr::new(symbol, link_name.span()))
}

fn snake_case_argument(function: &Ident, argument: &FnArg) -> Result<TokenStream, LevelZeroError> {
    let unnamed = || LevelZeroError::UnnamedArgument {
        function: function.to_string(),
        argument: argument.to_token_stream().to_string(),
    };
    let FnArg::Typed(typed) = argument else {
        return Err(unnamed());
    };
    let Pat::Ident(name) = &*typed.pat else {
        return Err(unnamed());
    };
    let name = format_ident!("{}", snake_case(&name.ident.to_string()));
    let ty = &typed.ty;
    Ok(quote!(#name: #ty))
}

fn result_type(items: &[Item]) -> Result<Item, LevelZeroError> {
    let codes = items
        .iter()
        .find_map(|item| match item {
            Item::Enum(codes) if codes.ident == KNOWN_RESULT => Some(codes),
            _ => None,
        })
        .ok_or(LevelZeroError::NoResultEnum)?;
    let repr = codes
        .attrs
        .iter()
        .find(|attribute| attribute.path().is_ident("repr"))
        .ok_or(LevelZeroError::ResultEnumWithoutRepr)?;
    let integer: Type = repr.parse_args().map_err(LevelZeroError::ResultRepr)?;
    let name = format_ident!("{}", type_name(RESULT));
    let documentation = format!(
        " `{RESULT}`, the result code that a function returns, which may be a code that the header \
         does not define. [`{KNOWN_RESULT}`] is the enum of the codes that it defines."
    );
    Ok(parse_quote! {
        #[doc = #documentation]
        #[repr(transparent)]
        #[must_use]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct #name(pub #integer);
    })
}

#[derive(Debug)]
pub(crate) enum LevelZeroError {
    NotAFunction { item: String },
    Variadic { function: String },
    LinkNameNotAString { function: String },
    LinkNameNotVerbatim { function: String, link_name: String },
    UnnamedArgument { function: String, argument: String },
    NoResultEnum,
    ResultEnumWithoutRepr,
    ResultRepr(syn::Error),
}

impl fmt::Display for LevelZeroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAFunction { item } => {
                write!(
                    f,
                    "the extern block declares `{item}`, which is no function"
                )
            }
            Self::Variadic { function } => write!(
                f,
                "{function} takes a variable number of arguments, which a function of the table \
                 cannot take"
            ),
            Self::LinkNameNotAString { function } => {
                write!(f, "the link_name of {function} is no string")
            }
            Self::LinkNameNotVerbatim {
                function,
                link_name,
            } => write!(
                f,
                "the link name {link_name:?} of {function} does not start with {VERBATIM_SYMBOL:?}, \
                 so LLVM may add a prefix to it"
            ),
            Self::UnnamedArgument { function, argument } => {
                write!(f, "the argument `{argument}` of {function} has no name")
            }
            Self::NoResultEnum => write!(
                f,
                "no item that bindgen generated is the enum {KNOWN_RESULT} of {RESULT_ENUM}"
            ),
            Self::ResultEnumWithoutRepr => write!(
                f,
                "the enum {KNOWN_RESULT} has no #[repr], which gives the integer of {RESULT}"
            ),
            Self::ResultRepr(_) => write!(f, "the #[repr] of the enum {KNOWN_RESULT} is no type"),
        }
    }
}

impl Error for LevelZeroError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ResultRepr(source) => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use syn::{Attribute, Fields};

    use super::*;

    #[test]
    fn a_tag_and_its_typedef_have_one_name_and_a_handle_points_to_its_object() {
        assert_eq!(type_name("_ze_device_properties_t"), "ZeDeviceProperties");
        assert_eq!(type_name("ze_device_properties_t"), "ZeDeviceProperties");
        assert_eq!(type_name("ze_device_handle_t"), "ZeDeviceHandle");
        assert_eq!(type_name("_ze_device_handle_t"), "ZeDevice");
    }

    #[test]
    fn the_enum_of_the_result_codes_is_named_for_the_codes_that_the_header_defines() {
        assert_eq!(
            rust_name(ItemKind::Type, "_ze_result_t").as_deref(),
            Some("ZeKnownResult")
        );
        assert_eq!(
            rust_name(ItemKind::Type, "ze_result_t").as_deref(),
            Some("ZeResult")
        );
        assert_eq!(
            rust_name(ItemKind::Function, "zeInitDrivers").as_deref(),
            Some("ze_init_drivers")
        );
        assert_eq!(rust_name(ItemKind::Var, "ZE_MAX_DEVICE_NAME"), None);
    }

    #[test]
    fn only_the_enumerators_of_the_result_codes_become_variants() {
        let variant = |enum_name, enumerator| {
            LevelZeroItems.enum_variant_name(enum_name, enumerator, EnumVariantValue::Unsigned(0))
        };
        assert_eq!(
            variant(Some("enum _ze_result_t"), "ZE_RESULT_ERROR_DEVICE_LOST").as_deref(),
            Some("ErrorDeviceLost")
        );
        assert_eq!(variant(Some("_ze_result_t"), "ZE_RESULT_SUCCESS"), None);
        assert_eq!(variant(Some("enum _ze_result_t"), "ZE_SUCCESS"), None);
        assert_eq!(
            variant(Some("enum _ze_device_type_t"), "ZE_RESULT_GPU"),
            None
        );
        assert_eq!(variant(None, "ZE_RESULT_SUCCESS"), None);
    }

    #[test]
    fn the_result_has_the_integer_of_the_enum_and_a_declaration_becomes_an_entry() {
        let mut file = syn::parse_file(
            r#"
            #[repr(i32)]
            pub enum ZeKnownResult { Success = 0 }
            unsafe extern "C" {
                #[doc = " Lists the drivers."]
                #[link_name = "\u{1}zeInitDrivers"]
                pub fn ze_init_drivers(pCount: *mut u32) -> ZeResult;
            }
            "#,
        )
        .unwrap();

        with_loaded_functions(&mut file).unwrap();

        let result = file
            .items
            .iter()
            .find_map(|item| match item {
                Item::Struct(result) if result.ident == "ZeResult" => Some(result),
                _ => None,
            })
            .expect("the struct of the result");
        let Fields::Unnamed(fields) = &result.fields else {
            panic!("the result is no tuple struct");
        };
        let [integer] = fields.unnamed.iter().collect::<Vec<_>>()[..] else {
            panic!("the result has not one field");
        };
        assert_eq!(integer.ty.to_token_stream().to_string(), "i32");

        let table = file
            .items
            .iter()
            .find_map(|item| match item {
                Item::Macro(table) if table.mac.path.is_ident("loaded_functions") => Some(table),
                _ => None,
            })
            .expect("the invocation of loaded_functions!");
        let entry = quote! {
            #[doc = " Lists the drivers."]
            ze_init_drivers(ZeInitDriversArguments) = "zeInitDrivers":
                unsafe extern "C" fn(p_count: *mut u32) -> ZeResult;
        };
        assert_eq!(table.mac.tokens.to_string(), entry.to_string());
    }

    #[test]
    fn a_declaration_of_another_item_than_a_function_fails() {
        let mut file = syn::parse_file(
            r#"
            #[repr(u32)]
            pub enum ZeKnownResult { Success = 0 }
            unsafe extern "C" { pub static ZE_COUNT: u32; }
            "#,
        )
        .unwrap();
        let error = with_loaded_functions(&mut file).unwrap_err();
        assert!(matches!(error, LevelZeroError::NotAFunction { .. }));
    }

    #[test]
    fn a_link_name_that_llvm_may_change_fails() {
        let attribute: Attribute = parse_quote!(#[link_name = "zeInitDrivers"]);
        let error = link_name_value(&format_ident!("ze_init_drivers"), &attribute.meta);
        assert!(matches!(
            error,
            Err(LevelZeroError::LinkNameNotVerbatim { .. })
        ));
    }
}
