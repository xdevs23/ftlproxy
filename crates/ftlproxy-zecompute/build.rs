// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;

use ftlproxy_compute::{OPENCL_KERNEL, OPENCL_KERNEL_FILE};
use ftlproxy_spirv::OpenClKernel;

fn main() -> ExitCode {
    ftlproxy_out_dir::finish_build_script(ftlproxy_spirv::compile_opencl_c(&OpenClKernel {
        name: "complement.cl",
        text: OPENCL_KERNEL,
        file: Path::new(OPENCL_KERNEL_FILE),
    }))
}
