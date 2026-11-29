// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_compute::{Checked, report};
use ftlproxy_report::NextStep;
use serde::Serialize;

use crate::error::GlTestError;
use crate::pci;
use crate::scene::Pixel;

pub type Report = report::Report<Gpu, Step, ResultCode, Checked<Pixel, [u8; 4]>>;

pub type Failed = ftlproxy_report::Failed<Step, ResultCode>;

#[derive(Serialize)]
pub struct Gpu {
    #[serde(flatten)]
    pub function: pci::Function,
    pub gl: Option<Gl>,
}

#[derive(Serialize)]
pub struct Gl {
    pub renderer: String,
    pub version: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    LoadEgl,
    Display,
    Initialize,
    Device,
    BindApi,
    Config,
    Context,
    MakeCurrent,
    Target,
    Program,
    Palette,
    Draw,
    Read,
    Teardown,
    Write,
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::LoadEgl => "check that libEGL.so.1, the EGL of libglvnd, is installed",
            Step::Display => {
                "check that libglvnd finds the EGL vendor file of Mesa, and that the EGL of Mesa \
                 offers the surfaceless platform of EGL_MESA_platform_surfaceless"
            }
            Step::Initialize => {
                "check the kernel log for an error of the GPU driver when the render node was \
                 opened"
            }
            Step::Device => {
                "check that EGL offers EGL_EXT_device_query and EGL_EXT_device_drm_render_node, \
                 and that sysfs shows the PCI function of the render node"
            }
            Step::BindApi | Step::Config => {
                "check that MESA_LOADER_DRIVER_OVERRIDE is set to a driver of Mesa for the GPU"
            }
            Step::Context => {
                "check that the driver of MESA_LOADER_DRIVER_OVERRIDE offers OpenGL 4.6 core"
            }
            Step::MakeCurrent => {
                "check the kernel log for an error of the GPU driver when the context was made \
                 current"
            }
            Step::Target | Step::Palette => {
                "check the kernel log for an allocation of the GPU driver that failed"
            }
            Step::Program => "read the log of the compiler or the linker in the error",
            Step::Draw => "check the kernel log and the relay log for an EXEC call that failed",
            Step::Read => "check the kernel log for a hang or a reset of the GPU",
            Step::Teardown => {
                "check the kernel log for an error of the GPU driver when the context was \
                 destroyed"
            }
            Step::Write => "check that the directory of --output can be written",
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "api", content = "code", rename_all = "snake_case")]
pub enum ResultCode {
    Egl(i32),
    Gl(u32),
}

impl From<GlTestError> for Failed {
    fn from(error: GlTestError) -> Failed {
        Failed::of_error(error.step(), error.result_code(), &error)
    }
}
