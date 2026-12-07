// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    println!("cargo::rustc-check-cfg=cfg(ftlproxy_kbuild)");
    ftlproxy_build_script::write_registrations(Path::new(env!("CARGO_MANIFEST_DIR")))
}
