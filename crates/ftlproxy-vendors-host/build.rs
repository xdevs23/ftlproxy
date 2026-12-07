// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    ftlproxy_build_script::write_registrations(Path::new(env!("CARGO_MANIFEST_DIR")))
}
