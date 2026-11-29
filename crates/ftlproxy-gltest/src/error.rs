// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use khronos_egl as egl;

use crate::report::{ResultCode, Step};

#[derive(Debug)]
pub enum GlTestError {
    LoadEgl(egl::LoadError<libloading::Error>),
    Egl { step: Step, source: egl::Error },
    MissingFunction(&'static str),
    MissingRenderNode,
    Sysfs { path: PathBuf, source: io::Error },
    MissingConfig,
    GlCall { step: Step, message: String },
    Gl { step: Step, code: u32 },
    Incomplete { status: u32 },
    Compile { shader: &'static str, log: String },
    Link { fragment: &'static str, log: String },
    MissingUniform(&'static str),
    CreateOutput(io::Error),
    WriteImage(png::EncodingError),
    WriteReport(io::Error),
}

impl GlTestError {
    #[must_use]
    pub fn step(&self) -> Step {
        match self {
            GlTestError::LoadEgl(_) => Step::LoadEgl,
            GlTestError::Egl { step, .. }
            | GlTestError::GlCall { step, .. }
            | GlTestError::Gl { step, .. } => *step,
            GlTestError::MissingFunction(_)
            | GlTestError::MissingRenderNode
            | GlTestError::Sysfs { .. } => Step::Device,
            GlTestError::MissingConfig => Step::Config,
            GlTestError::Incomplete { .. } => Step::Target,
            GlTestError::Compile { .. }
            | GlTestError::Link { .. }
            | GlTestError::MissingUniform(_) => Step::Program,
            GlTestError::CreateOutput(_)
            | GlTestError::WriteImage(_)
            | GlTestError::WriteReport(_) => Step::Write,
        }
    }

    #[must_use]
    pub fn result_code(&self) -> Option<ResultCode> {
        match self {
            GlTestError::Egl { source, .. } => Some(ResultCode::Egl(source.native())),
            GlTestError::Gl { code, .. } => Some(ResultCode::Gl(*code)),
            GlTestError::LoadEgl(_)
            | GlTestError::MissingFunction(_)
            | GlTestError::MissingRenderNode
            | GlTestError::Sysfs { .. }
            | GlTestError::MissingConfig
            | GlTestError::GlCall { .. }
            | GlTestError::Incomplete { .. }
            | GlTestError::Compile { .. }
            | GlTestError::Link { .. }
            | GlTestError::MissingUniform(_)
            | GlTestError::CreateOutput(_)
            | GlTestError::WriteImage(_)
            | GlTestError::WriteReport(_) => None,
        }
    }
}

impl fmt::Display for GlTestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GlTestError::LoadEgl(_) => f.write_str("EGL cannot be loaded"),
            GlTestError::Egl { .. } => f.write_str("an EGL call failed"),
            GlTestError::MissingFunction(name) => write!(f, "EGL does not offer {name}"),
            GlTestError::MissingRenderNode => {
                f.write_str("EGL does not show a DRM render node of the device")
            }
            GlTestError::Sysfs { path, .. } => write!(f, "{} cannot be read", path.display()),
            GlTestError::MissingConfig => {
                f.write_str("EGL does not offer a config that renders OpenGL")
            }
            GlTestError::GlCall { message, .. } => write!(f, "an OpenGL call failed: {message}"),
            GlTestError::Gl { code, .. } => write!(f, "OpenGL error {code:#x}"),
            GlTestError::Incomplete { status } => {
                write!(f, "the framebuffer is incomplete: status {status:#x}")
            }
            GlTestError::Compile { shader, log } => {
                write!(f, "the shader {shader} does not compile: {log}")
            }
            GlTestError::Link { fragment, log } => {
                write!(f, "the program of {fragment} does not link: {log}")
            }
            GlTestError::MissingUniform(name) => {
                write!(f, "the program does not declare the uniform {name}")
            }
            GlTestError::CreateOutput(_) => f.write_str("the output directory cannot be created"),
            GlTestError::WriteImage(_) => f.write_str("the image file cannot be written"),
            GlTestError::WriteReport(_) => f.write_str("the report file cannot be written"),
        }
    }
}

impl Error for GlTestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            GlTestError::LoadEgl(source) => Some(source),
            GlTestError::Egl { source, .. } => Some(source),
            GlTestError::Sysfs { source, .. }
            | GlTestError::CreateOutput(source)
            | GlTestError::WriteReport(source) => Some(source),
            GlTestError::WriteImage(source) => Some(source),
            GlTestError::MissingFunction(_)
            | GlTestError::MissingRenderNode
            | GlTestError::MissingConfig
            | GlTestError::GlCall { .. }
            | GlTestError::Gl { .. }
            | GlTestError::Incomplete { .. }
            | GlTestError::Compile { .. }
            | GlTestError::Link { .. }
            | GlTestError::MissingUniform(_) => None,
        }
    }
}
