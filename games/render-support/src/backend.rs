// SPDX-License-Identifier: GPL-3.0-only

use bevy::prelude::default;
use bevy::render::RenderPlugin;
use bevy::render::settings::WgpuSettings;
use clap::ValueEnum;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    Vulkan,
    Gl,
}

impl Backend {
    #[must_use]
    pub fn to_wgpu_backend(self) -> wgpu::Backend {
        match self {
            Backend::Vulkan => wgpu::Backend::Vulkan,
            Backend::Gl => wgpu::Backend::Gl,
        }
    }
}

impl TryFrom<wgpu::Backend> for Backend {
    type Error = wgpu::Backend;

    fn try_from(backend: wgpu::Backend) -> Result<Backend, wgpu::Backend> {
        match backend {
            wgpu::Backend::Vulkan => Ok(Backend::Vulkan),
            wgpu::Backend::Gl => Ok(Backend::Gl),
            other => Err(other),
        }
    }
}

#[must_use]
pub fn render_plugin(backend: Option<Backend>) -> RenderPlugin {
    let mut settings = WgpuSettings::default();
    if let Some(backend) = backend {
        settings.backends = Some(backend.to_wgpu_backend().into());
    }
    RenderPlugin {
        render_creation: settings.into(),
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backend_converts_to_wgpu_and_back_and_other_backends_do_not() {
        for backend in [Backend::Vulkan, Backend::Gl] {
            assert_eq!(Backend::try_from(backend.to_wgpu_backend()), Ok(backend));
        }
        assert_eq!(
            Backend::try_from(wgpu::Backend::Metal),
            Err(wgpu::Backend::Metal)
        );
    }
}
