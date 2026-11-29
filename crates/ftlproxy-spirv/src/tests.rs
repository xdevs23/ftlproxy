// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::io;

use super::{Compiler, SpirvError, read_shaders};

#[test]
fn a_missing_directory_fails_with_its_path_and_the_not_found_cause() {
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("shaders");

    let error = read_shaders(&directory).unwrap_err();

    assert!(
        matches!(
            error,
            SpirvError::ReadDirectory { ref path, ref source }
                if *path == directory && source.kind() == io::ErrorKind::NotFound
        ),
        "{error:?}"
    );
}

#[test]
fn a_compiler_that_does_not_exist_fails_to_start_and_names_its_variable() {
    let parent = tempfile::tempdir().unwrap();
    let compiler = Compiler {
        variable: "FTLPROXY_TEST_COMPILER",
        path: parent.path().join("missing"),
    };

    let error = compiler
        .run(&mut compiler.command(), &parent.path().join("a.comp"))
        .unwrap_err();

    assert!(
        matches!(
            error,
            SpirvError::StartCompiler { variable: "FTLPROXY_TEST_COMPILER", ref compiler, .. }
                if *compiler == parent.path().join("missing")
        ),
        "{error:?}"
    );
}

#[test]
fn only_the_regular_files_named_after_a_stage_are_shaders() {
    let directory = tempfile::tempdir().unwrap();
    for file in [
        "a.comp",
        "common.glsl",
        ".a.comp.swp",
        "a.comp~",
        "notes.txt",
    ] {
        fs::write(directory.path().join(file), "").unwrap();
    }
    fs::create_dir(directory.path().join("b.frag")).unwrap();

    let shaders: Vec<_> = read_shaders(directory.path())
        .unwrap()
        .iter()
        .map(fs::DirEntry::file_name)
        .collect();

    assert_eq!(shaders, ["a.comp"]);
}
