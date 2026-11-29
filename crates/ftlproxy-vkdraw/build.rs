// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    ftlproxy_out_dir::finish_build_script(ftlproxy_spirv::compile_shaders(
        Path::new("shaders"),
        &[],
    ))
}
