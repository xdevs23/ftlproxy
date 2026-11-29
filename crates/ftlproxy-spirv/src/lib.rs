// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod error;
#[cfg(test)]
mod tests;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use ftlproxy_out_dir::OutDir;

pub use error::SpirvError;

const GLSLANG: &str = "FTLPROXY_GLSLANG";

const OPENCL_CLANG: &str = "FTLPROXY_OPENCL_CLANG";

// The extensions by which glslang reads the stage of a shader, as `glslangValidator --help` of
// glslang 16.6.0 lists them, checked on 2026-11-22.
const STAGES: [&str; 14] = [
    "vert", "tesc", "tese", "geom", "frag", "comp", "mesh", "task", "rgen", "rint", "rahit",
    "rchit", "rmiss", "rcall",
];

pub struct GeneratedHeader<'a> {
    pub name: &'a str,
    pub text: &'a str,
}

pub struct OpenClKernel<'a> {
    pub name: &'a str,
    pub text: &'a str,
    pub file: &'a Path,
}

/// # Errors
///
/// Fails when the variable of glslang is not set, `directory` cannot be read, a header cannot be
/// written, or glslang fails on a shader.
pub fn compile_shaders(directory: &Path, headers: &[GeneratedHeader]) -> Result<(), SpirvError> {
    println!("cargo::rerun-if-changed={}", directory.display());
    let glslang = Compiler::named_by(GLSLANG)?;
    let out_dir = OutDir::of_build_script()?;
    for header in headers {
        let _found_through_include = out_dir.write(header.name, header.text)?;
    }
    let mut include = OsString::from("-I");
    include.push(out_dir.path());
    for shader in read_shaders(directory)? {
        let path = shader.path();
        glslang.run(
            glslang
                .command()
                .args(["-V", "--target-env", "vulkan1.3"])
                .arg(&include)
                .arg("-o")
                .arg(spirv_path(out_dir.path(), &shader.file_name()))
                .arg(&path),
            &path,
        )?;
    }
    Ok(())
}

/// # Errors
///
/// Fails when the variable of clang is not set, the kernel cannot be written, or clang fails on it.
pub fn compile_opencl_c(kernel: &OpenClKernel) -> Result<(), SpirvError> {
    let clang = Compiler::named_by(OPENCL_CLANG)?;
    let out_dir = OutDir::of_build_script()?;
    let path = out_dir.write(kernel.name, kernel.text)?;
    clang.run(
        clang
            .command()
            .args(["-cl-std=CL2.0", "--target=spirv64v1.2", "-O2", "-c", "-o"])
            .arg(spirv_path(out_dir.path(), OsStr::new(kernel.name)))
            .arg(&path),
        kernel.file,
    )
}

struct Compiler {
    variable: &'static str,
    path: PathBuf,
}

impl Compiler {
    fn named_by(variable: &'static str) -> Result<Self, SpirvError> {
        println!("cargo::rerun-if-env-changed={variable}");
        env::var_os(variable)
            .map(|path| Compiler {
                variable,
                path: path.into(),
            })
            .ok_or(SpirvError::CompilerUnset { variable })
    }

    fn command(&self) -> Command {
        Command::new(&self.path)
    }

    fn run(&self, command: &mut Command, file: &Path) -> Result<(), SpirvError> {
        let status = command
            .status()
            .map_err(|source| SpirvError::StartCompiler {
                variable: self.variable,
                compiler: self.path.clone(),
                source,
            })?;
        if status.success() {
            return Ok(());
        }
        let (compiler, file) = (self.path.clone(), file.to_owned());
        Err(match status.code() {
            Some(code) => SpirvError::CompileFailed {
                compiler,
                file,
                code,
            },
            None => SpirvError::CompilerStopped {
                compiler,
                file,
                status,
            },
        })
    }
}

fn read_shaders(directory: &Path) -> Result<Vec<DirEntry>, SpirvError> {
    let failed = |source: io::Error| SpirvError::ReadDirectory {
        path: directory.to_owned(),
        source,
    };
    let mut shaders = Vec::new();
    for entry in fs::read_dir(directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if is_shader(&entry).map_err(failed)? {
            shaders.push(entry);
        }
    }
    Ok(shaders)
}

fn is_shader(entry: &DirEntry) -> io::Result<bool> {
    let path = entry.path();
    let stage = path.extension().and_then(OsStr::to_str);
    Ok(entry.file_type()?.is_file() && stage.is_some_and(|stage| STAGES.contains(&stage)))
}

fn spirv_path(out_dir: &Path, name: &OsStr) -> PathBuf {
    let mut file = name.to_owned();
    file.push(".spv");
    out_dir.join(file)
}
