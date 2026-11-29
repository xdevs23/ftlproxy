// SPDX-License-Identifier: GPL-3.0-only

use super::*;

fn file(text: &str) -> SourceFile {
    SourceFile {
        path: "src/lib.rs".into(),
        text: text.to_owned(),
    }
}

fn krate() -> FoundIn {
    FoundIn::Crate {
        name: "krate".to_owned(),
        layer: Layer::Worker,
    }
}

fn mentions_in(text: &str, vendors: &[&str]) -> Vec<VendorMention> {
    find_mentions(&krate(), &[file(text)], &vendors.iter().copied().collect())
}

fn names(text: &str) -> bool {
    !mentions_in(text, &["xe"]).is_empty()
}

#[test]
fn mention_has_where_it_was_found_the_file_the_line_and_the_vendor() {
    let found = mentions_in("fn fine() {}\n// The xe driver.\n", &["xe"]);

    assert_eq!(
        found,
        [VendorMention {
            found_in: krate(),
            path: "src/lib.rs".into(),
            line: 2,
            vendor: "xe".to_owned(),
        }]
    );
}

#[test]
fn mention_in_a_directory_names_the_directory() {
    let directory = FoundIn::Directory("module/driver".into());

    let found = find_mentions(
        &directory,
        &[file("match vendor { Vendor::Xe(_) => {} }")],
        &BTreeSet::from(["xe"]),
    );

    assert_eq!(
        found
            .iter()
            .map(|mention| &mention.found_in)
            .collect::<Vec<_>>(),
        [&directory]
    );
}

#[test]
fn name_is_found_in_every_way_that_code_and_comments_write_it() {
    for text in [
        "// the xe driver",
        "/// `ftlproxy-uapi-xe` has the layout",
        "let name = \"Xe\";",
        "struct XeDevice;",
        "struct XEDevice;",
        "fn open_xe_device() {}",
        "const DRM_XE_DEVICE_QUERY: u32 = 0;",
        "let generation = \"Xe2 Graphics\";",
        "fn xe() {}",
        "XE",
    ] {
        assert!(names(text), "{text}");
    }
}

#[test]
fn words_that_only_contain_the_name_are_not_found() {
    for text in [
        "fn execute(next: &str, context: Index) {}",
        "let hex = 0xe2;",
        "let text = \"complex pixels\";",
        "struct Xerox;",
        "let xenon = 1;",
    ] {
        assert!(!names(text), "{text}");
    }
}

#[test]
fn name_followed_by_more_upper_case_letters_is_not_found() {
    assert!(!names("struct XEVM;"));
}

#[test]
fn name_with_digits_in_it_is_a_word_of_its_own() {
    let found = mentions_in(
        "let driver = \"i915\";\nlet other = \"i915x\";\n",
        &["i915"],
    );

    assert_eq!(
        found.iter().map(|mention| mention.line).collect::<Vec<_>>(),
        [1]
    );
}

#[test]
fn line_with_two_names_of_one_vendor_is_found_once_and_with_two_vendors_twice() {
    assert_eq!(mentions_in("xe and Xe2", &["xe"]).len(), 1);
    assert_eq!(mentions_in("xe and amd", &["amd", "xe"]).len(), 2);
}

#[test]
fn no_vendor_is_no_mention() {
    assert_eq!(mentions_in("// The xe driver.", &[]), []);
}
