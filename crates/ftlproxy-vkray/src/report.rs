// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_report::{NextStep, Outcome};
use ftlproxy_vulkan::Gpu;
use serde::Serialize;

use crate::compare::Comparison;
use crate::gpu::{BuildSizes, StructureSizes};

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub device: Option<Gpu>,
    pub acceleration_structures: Option<Structures>,
    pub ray_query: Option<Comparison>,
    pub pipeline: Option<Comparison>,
    pub failed: Option<Failed>,
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        self.failed.is_none()
            && [&self.ray_query, &self.pipeline]
                .iter()
                .all(|comparison| comparison.as_ref().is_some_and(Comparison::matched))
    }
}

#[derive(Serialize)]
pub(crate) struct Structures {
    pub bottom_levels: Vec<Built>,
    pub top_level: Built,
}

impl From<&StructureSizes> for Structures {
    fn from(sizes: &StructureSizes) -> Structures {
        Structures {
            bottom_levels: sizes.bottom_levels.iter().map(Built::from).collect(),
            top_level: Built::from(&sizes.top_level),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Built {
    pub primitives: u32,
    pub size: u64,
    pub scratch_size: u64,
}

impl From<&BuildSizes> for Built {
    fn from(sizes: &BuildSizes) -> Built {
        Built {
            primitives: sizes.primitives,
            size: sizes.structure,
            scratch_size: sizes.scratch,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Capabilities,
    Build,
    Pipelines,
    Descriptors,
    RayQuery,
    TraceRays,
    Compare,
    Output,
    #[serde(untagged)]
    Vulkan(ftlproxy_vulkan::Step),
}

impl From<ftlproxy_vulkan::Step> for Step {
    fn from(step: ftlproxy_vulkan::Step) -> Step {
        Step::Vulkan(step)
    }
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Capabilities => {
                "check with vulkaninfo which of the extensions and the features in the error the \
                 device does not offer"
            }
            Step::Build => {
                "check the kernel log for an allocation of the GPU driver that failed, and the \
                 relay log for an EXEC call that failed"
            }
            Step::Pipelines => {
                "check the error of the call that failed, which shows whether the device takes the \
                 SPIR-V of the shaders of the crate"
            }
            Step::Descriptors => {
                "check the kernel log for an allocation of the GPU driver that failed"
            }
            Step::RayQuery | Step::TraceRays => {
                "check the kernel log and the relay log for an EXEC call that failed, the kernel \
                 log for a hang or a reset of the GPU, and the error for a pixel that the shaders \
                 did not write"
            }
            Step::Compare => {
                "report a fault of ftlproxy-vkray: a traced image has another size than the reference"
            }
            Step::Output => "check that the directory of --output exists and can be written",
            Step::Vulkan(step) => step.next_step(),
        }
    }
}

pub(crate) type Failed = ftlproxy_vulkan::Failed<Step>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{Image, Outcome as Found, Sample, Traced, compare};
    use crate::scene::Scene;

    #[test]
    fn a_run_passes_only_when_both_paths_match_and_no_step_failed() {
        let sky = Sample {
            outcome: Found::Miss,
            color: [0.5; 3],
        };
        let camera = Scene::fixed().camera;
        let (width, height) = (camera.width, camera.height);
        let expected = Image::from_fn(width, height, |_| sky);
        let compared =
            |got: Traced| compare(&expected, &Image::from_fn(width, height, |_| got)).ok();
        let differing = Sample {
            color: [0.0; 3],
            ..sky
        };
        let report = |ray_query, pipeline, failed: Option<Failed>| Report {
            ray_query,
            pipeline,
            failed,
            ..Report::default()
        };
        assert!(report(compared(Ok(sky)), compared(Ok(sky)), None).passed());
        assert!(!report(compared(Ok(sky)), None, None).passed());
        assert!(!report(compared(Ok(sky)), compared(Ok(differing)), None).passed());
        let failed = Failed::found(Step::TraceRays, &"failed");
        assert!(!report(compared(Ok(sky)), compared(Ok(sky)), Some(failed)).passed());
    }
}
