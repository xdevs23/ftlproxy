// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use bindgen::callbacks::{DeriveTrait, ImplementsTrait, ParseCallbacks};
use serde::Deserialize;

use crate::error::GenerateError;
use crate::names::{RustNames, upper_camel_case};
use crate::search::HeaderSearch;
use crate::{with_zerocopy_derives, write_bindings};

const INCLUDING_FILE: &str = "ftlproxy_layouts.h";

/// The layouts and constants that a run generates from headers outside the Linux uAPI headers,
/// such as those of a driver that Linux does not carry.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutSelection {
    /// The generated file.
    pub(crate) file: String,
    /// The directories under the root directory in which clang looks for the headers, in order.
    include: Vec<PathBuf>,
    /// The macros that clang defines before it reads the headers.
    defines: Vec<String>,
    /// The headers.
    headers: Vec<String>,
    /// Patterns of the names of the types to generate. The types that they contain come along.
    types: Vec<String>,
    /// Patterns of the names of the constants to generate.
    constants: Vec<String>,
    /// Types that the layouts carry as the named Rust integer, such as a pointer type whose values
    /// the layouts carry as numbers.
    integers: BTreeMap<String, String>,
}

impl LayoutSelection {
    pub(crate) fn read(path: &Path) -> Result<Self, GenerateError> {
        let text = fs::read_to_string(path).map_err(|source| GenerateError::ReadFile {
            path: path.to_owned(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| GenerateError::LayoutSelection {
            path: path.to_owned(),
            source,
        })
    }

    fn search(&self, root: &Path) -> HeaderSearch {
        HeaderSearch {
            directories: self.include.iter().map(|dir| root.join(dir)).collect(),
            defines: self.defines.clone(),
        }
    }

    fn including_header(&self) -> String {
        self.headers
            .iter()
            .map(|header| format!("#include <{header}>"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The blocklisted types that the layouts carry as integers, which implement every trait that bindgen
/// derives, as an integer does.
#[derive(Debug)]
struct IntegerTypes(BTreeSet<String>);

impl ParseCallbacks for IntegerTypes {
    fn blocklisted_type_implements_trait(
        &self,
        name: &str,
        _derive_trait: DeriveTrait,
    ) -> Option<ImplementsTrait> {
        self.0.contains(name).then_some(ImplementsTrait::Yes)
    }
}

pub(crate) fn generate_layouts(
    root: &Path,
    selection: &LayoutSelection,
    out: &Path,
    scratch: &Path,
) -> Result<(), GenerateError> {
    let headers = selection.headers.join(", ");
    let work = scratch.join(&selection.file);
    crate::create_directory(&work)?;
    let including_path = work.join(INCLUDING_FILE);
    fs::write(&including_path, selection.including_header()).map_err(|source| {
        GenerateError::WriteFile {
            path: including_path.clone(),
            source,
        }
    })?;
    let builder = bindgen::Builder::default()
        .header(crate::utf8(&including_path)?)
        .clang_args(selection.search(root).clang_args()?)
        .use_core()
        .ctypes_prefix("core::ffi")
        .prepend_enum_name(false)
        .derive_default(true)
        .explicit_padding(true)
        .disable_untagged_union()
        .anon_fields_prefix("anon_")
        .generate_comments(false)
        .layout_tests(false)
        .clang_macro_fallback()
        .clang_macro_fallback_build_dir(crate::utf8(&work)?)
        .parse_callbacks(Box::new(RustNames))
        .formatter(bindgen::Formatter::Prettyplease);
    let builder = selection
        .types
        .iter()
        .fold(builder, bindgen::Builder::allowlist_type);
    let builder = selection
        .constants
        .iter()
        .fold(builder, bindgen::Builder::allowlist_var);
    let builder = builder.parse_callbacks(Box::new(IntegerTypes(
        selection.integers.keys().cloned().collect(),
    )));
    let builder = selection
        .integers
        .iter()
        .fold(builder, |builder, (name, integer)| {
            builder
                .blocklist_type(name)
                .raw_line(format!("pub type {} = {integer};", upper_camel_case(name)))
        });
    write_bindings(builder, &headers, out, &selection.file, |generated| {
        with_zerocopy_derives(generated).map_err(|source| GenerateError::Syntax {
            file: selection.file.clone(),
            source,
        })
    })
}

#[cfg(test)]
mod tests {
    use std::process;

    use syn::Item;

    use super::*;

    const SAMPLE_HEADER: &str = r"
        typedef unsigned int SampleU32;
        typedef void *SamplePtr64;
        #define SAMPLE_BASE(i) i
        #define SAMPLE_CMD_PING (200 + 3)
        #define SAMPLE_CMD_FROM_FN SAMPLE_BASE(42)
        #define SAMPLE_OTHER 7
        typedef struct {
            SampleU32 handle;
            SamplePtr64 params __attribute__((aligned(8)));
        } SAMPLE_CALL_PARAMETERS;
        typedef struct { SampleU32 unused; } SAMPLE_UNSELECTED;
    ";

    #[test]
    fn a_selection_binds_its_types_with_pointers_as_integers_and_its_constants() {
        let root = env_dir("layouts");
        let (inc, out, scratch) = (root.join("inc"), root.join("out"), root.join("scratch"));
        for directory in [&inc, &out, &scratch] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(inc.join("sample.h"), SAMPLE_HEADER).unwrap();
        let selection: LayoutSelection = toml::from_str(
            r#"
            file = "sample_layouts.rs"
            include = ["inc"]
            defines = []
            headers = ["sample.h"]
            types = ["SAMPLE_CALL_PARAMETERS"]
            constants = ["SAMPLE_CMD_.*"]
            integers = { SamplePtr64 = "u64" }
            "#,
        )
        .unwrap();

        generate_layouts(&root, &selection, &out, &scratch).unwrap();

        let generated =
            syn::parse_file(&fs::read_to_string(out.join("sample_layouts.rs")).unwrap()).unwrap();
        let names: Vec<String> = generated
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Struct(item) => Some(item.ident.to_string()),
                Item::Type(item) => Some(item.ident.to_string()),
                Item::Const(item) => Some(item.ident.to_string()),
                _ => None,
            })
            .collect();
        for name in [
            "Sampleptr64",
            "SampleCallParameters",
            "SAMPLE_CMD_PING",
            "SAMPLE_CMD_FROM_FN",
        ] {
            assert!(names.iter().any(|item| item == name), "{name} in {names:?}");
        }
        for name in ["SampleUnselected", "SAMPLE_OTHER"] {
            assert!(
                !names.iter().any(|item| item == name),
                "{name} in {names:?}"
            );
        }
        let text = fs::read_to_string(out.join("sample_layouts.rs")).unwrap();
        assert!(text.contains("pub type Sampleptr64 = u64;"), "{text}");
        assert!(text.contains("bindgen_padding_0"), "{text}");
        assert!(
            text.contains(
                "#[derive(Debug, Default, Copy, Clone)]\n#[derive(\n    zerocopy::FromBytes"
            ),
            "the struct with a pointer derives what an integer allows: {text}"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    fn env_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ftlproxy-uapi-gen-{name}-{}", process::id()))
    }
}
