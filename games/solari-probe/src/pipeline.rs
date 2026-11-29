// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use bevy::render::render_resource::{CachedPipeline, CachedPipelineState, PipelineDescriptor};
use bevy::shader::ShaderCacheError;
use serde::{Serialize, Serializer};

#[derive(Clone, Debug, Serialize)]
pub struct FailedPipeline {
    label: Option<String>,
    error: PipelineError,
}

impl FailedPipeline {
    pub fn of(pipeline: &CachedPipeline) -> Option<FailedPipeline> {
        let CachedPipelineState::Err(error) = &pipeline.state else {
            return None;
        };
        let label = match &pipeline.descriptor {
            PipelineDescriptor::RenderPipelineDescriptor(descriptor) => &descriptor.label,
            PipelineDescriptor::ComputePipelineDescriptor(descriptor) => &descriptor.label,
            PipelineDescriptor::MeshPipelineDescriptor(descriptor) => &descriptor.label,
        };
        Some(FailedPipeline {
            label: label.as_deref().map(str::to_owned),
            error: PipelineError::of(error)?,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum PipelineError {
    ProcessShader(String),
    CreateShaderModule(String),
}

impl PipelineError {
    fn of(error: &ShaderCacheError) -> Option<PipelineError> {
        match error {
            ShaderCacheError::ShaderNotLoaded(_)
            | ShaderCacheError::ShaderImportNotYetAvailable => None,
            ShaderCacheError::ProcessShaderError(message) => {
                Some(PipelineError::ProcessShader(message.clone()))
            }
            ShaderCacheError::CreateShaderModule(message) => {
                Some(PipelineError::CreateShaderModule(message.clone()))
            }
        }
    }
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PipelineError::ProcessShader(message) => {
                write!(f, "Bevy could not process a shader: {message}")
            }
            PipelineError::CreateShaderModule(message) => {
                write!(f, "wgpu could not create a shader module: {message}")
            }
        }
    }
}

impl Error for PipelineError {}

impl Serialize for PipelineError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use bevy::asset::AssetId;
    use bevy::render::render_resource::ComputePipelineDescriptor;

    use super::*;

    pub(crate) fn pipeline(label: &str, state: CachedPipelineState) -> CachedPipeline {
        let descriptor = ComputePipelineDescriptor {
            label: Some(label.to_owned().into()),
            ..Default::default()
        };
        CachedPipeline {
            descriptor: PipelineDescriptor::ComputePipelineDescriptor(Box::new(descriptor)),
            state,
        }
    }

    pub(crate) fn failed(label: &str) -> FailedPipeline {
        let error = ShaderCacheError::ProcessShaderError("unknown import".to_owned());
        FailedPipeline::of(&pipeline(label, CachedPipelineState::Err(error))).unwrap()
    }

    #[test]
    fn a_pipeline_that_waits_for_a_shader_has_not_failed_and_one_whose_shader_fails_has() {
        let waiting = [
            ShaderCacheError::ShaderNotLoaded(AssetId::default()),
            ShaderCacheError::ShaderImportNotYetAvailable,
        ];
        for error in waiting {
            let state = CachedPipelineState::Err(error);
            assert!(FailedPipeline::of(&pipeline("waiting", state)).is_none());
        }
        assert!(FailedPipeline::of(&pipeline("queued", CachedPipelineState::Queued)).is_none());
        let module = ShaderCacheError::CreateShaderModule("invalid SPIR-V".to_owned());
        let failed = FailedPipeline::of(&pipeline("lighting", CachedPipelineState::Err(module)));
        assert!(matches!(
            failed,
            Some(FailedPipeline {
                label: Some(label),
                error: PipelineError::CreateShaderModule(message),
            }) if label == "lighting" && message == "invalid SPIR-V"
        ));
    }

    #[test]
    fn a_failed_pipeline_is_reported_with_its_label_and_the_message_of_its_error() {
        assert_eq!(
            serde_json::to_value(failed("lighting")).unwrap(),
            serde_json::json!({
                "label": "lighting",
                "error": "Bevy could not process a shader: unknown import",
            })
        );
    }
}
