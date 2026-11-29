// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;

use ftlproxy_spirv::GeneratedHeader;
use ftlproxy_vkray_interface::GlslDeclarations;

fn main() -> ExitCode {
    let interface = GlslDeclarations.to_string();
    ftlproxy_out_dir::finish_build_script(ftlproxy_spirv::compile_shaders(
        Path::new("shaders"),
        &[GeneratedHeader {
            name: "interface.glsl",
            text: &interface,
        }],
    ))
}
