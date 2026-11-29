// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::Display;
use std::path::PathBuf;

use bevy::asset::{AssetLoadError, AssetPath, UntypedAssetLoadFailedEvent};
use bevy::prelude::Resource;
use bevy::render::error_handler::{ErrorType, RenderError};
use bevy::render::settings::WgpuFeatures;
use bevy::solari::SolariPlugins;
use ftlproxy_render_support::adapter::Adapter;
use ftlproxy_render_support::check::{self, CheckResult, CheckStatus};
use ftlproxy_render_support::frame::FrameError;
use serde::{Serialize, Serializer};

use crate::pipeline::FailedPipeline;
use crate::scene::VIEW_PIXELS;
use crate::shadow::{self, Measured};

#[derive(Resource, Serialize)]
pub struct SolariFeatures {
    #[serde(serialize_with = "names")]
    required: WgpuFeatures,
    #[serde(serialize_with = "names")]
    enabled: WgpuFeatures,
}

impl SolariFeatures {
    pub fn of(device: WgpuFeatures) -> SolariFeatures {
        let required = SolariPlugins::required_wgpu_features();
        SolariFeatures {
            required,
            enabled: required & device,
        }
    }

    pub fn complete(&self) -> bool {
        self.enabled == self.required
    }
}

fn names<S: Serializer>(features: &WgpuFeatures, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(features.iter_names().map(|(name, _)| name))
}

#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum End {
    Captured {
        image: PathBuf,
        #[serde(skip)]
        probes: Vec<Measured>,
    },
    ImageNotWritten {
        failure: FrameError,
        #[serde(skip)]
        probes: Vec<Measured>,
    },
    FrameUnreadable {
        failure: FrameError,
    },
    MissingFeatures,
    RenderError {
        kind: RenderErrorKind,
        description: String,
    },
    PipelinesFailed {
        pipelines: Vec<FailedPipeline>,
    },
    AssetFailed {
        path: AssetPath<'static>,
        #[serde(serialize_with = "display")]
        error: AssetLoadError,
    },
}

impl End {
    pub fn probes(&self) -> Option<&[Measured]> {
        match self {
            End::Captured { probes, .. } | End::ImageNotWritten { probes, .. } => Some(probes),
            End::FrameUnreadable { .. }
            | End::MissingFeatures
            | End::RenderError { .. }
            | End::PipelinesFailed { .. }
            | End::AssetFailed { .. } => None,
        }
    }
}

impl From<&RenderError> for End {
    fn from(error: &RenderError) -> End {
        End::RenderError {
            kind: error.ty.into(),
            description: error.description.clone(),
        }
    }
}

impl From<&UntypedAssetLoadFailedEvent> for End {
    fn from(failed: &UntypedAssetLoadFailedEvent) -> End {
        End::AssetFailed {
            path: failed.path.clone(),
            error: failed.error.clone(),
        }
    }
}

fn display<S: Serializer>(value: &impl Display, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderErrorKind {
    Internal,
    OutOfMemory,
    Validation,
    DeviceLost,
}

impl From<ErrorType> for RenderErrorKind {
    fn from(error: ErrorType) -> RenderErrorKind {
        match error {
            ErrorType::Internal => RenderErrorKind::Internal,
            ErrorType::OutOfMemory => RenderErrorKind::OutOfMemory,
            ErrorType::Validation => RenderErrorKind::Validation,
            ErrorType::DeviceLost => RenderErrorKind::DeviceLost,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    HardwareAdapter,
    SolariFeatures,
    TracedShadow,
    ImageWritten,
}

#[derive(Clone, Copy, Serialize)]
#[serde(into = "Vec<CheckResult<Check>>")]
pub struct Checks {
    hardware_adapter: CheckStatus,
    solari_features: CheckStatus,
    traced_shadow: CheckStatus,
    image_written: CheckStatus,
}

impl Checks {
    pub fn of(device_type: wgpu::DeviceType, features: &SolariFeatures, end: &End) -> Checks {
        let image_written = match end {
            End::Captured { .. } => CheckStatus::Passed,
            End::ImageNotWritten { .. } => CheckStatus::Failed,
            End::FrameUnreadable { .. }
            | End::MissingFeatures
            | End::RenderError { .. }
            | End::PipelinesFailed { .. }
            | End::AssetFailed { .. } => CheckStatus::NotDetermined,
        };
        Checks {
            hardware_adapter: CheckStatus::of(device_type != wgpu::DeviceType::Cpu),
            solari_features: CheckStatus::of(features.complete()),
            traced_shadow: (end.probes()).map_or(CheckStatus::NotDetermined, |probes| {
                CheckStatus::of(shadow::traced(probes))
            }),
            image_written,
        }
    }

    pub fn outcome(self) -> Outcome {
        if self.hardware_adapter == CheckStatus::Failed {
            Outcome::Failed
        } else if self.solari_features == CheckStatus::Failed {
            Outcome::Unsupported
        } else if (self.by_check().into_iter()).all(|(_, status)| status == CheckStatus::Passed) {
            Outcome::Passed
        } else {
            Outcome::Failed
        }
    }

    fn by_check(self) -> [(Check, CheckStatus); 4] {
        [
            (Check::HardwareAdapter, self.hardware_adapter),
            (Check::SolariFeatures, self.solari_features),
            (Check::TracedShadow, self.traced_shadow),
            (Check::ImageWritten, self.image_written),
        ]
    }
}

impl From<Checks> for Vec<CheckResult<Check>> {
    fn from(checks: Checks) -> Vec<CheckResult<Check>> {
        check::results(checks.by_check())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    Unsupported,
}

#[derive(Serialize)]
pub(crate) struct Report<'a> {
    pub adapter: Adapter,
    pub features: &'a SolariFeatures,
    pub view: [u32; 2],
    pub probes: Option<&'a [Measured]>,
    pub end: &'a End,
    pub checks: Checks,
    pub outcome: Outcome,
}

impl<'a> Report<'a> {
    pub(crate) fn of(
        adapter: Adapter,
        device_type: wgpu::DeviceType,
        features: &'a SolariFeatures,
        end: &'a End,
    ) -> Report<'a> {
        let checks = Checks::of(device_type, features, end);
        Report {
            adapter,
            features,
            view: VIEW_PIXELS.to_array(),
            probes: end.probes(),
            end,
            checks,
            outcome: checks.outcome(),
        }
    }
}

impl ftlproxy_render_support::report::Outcome for Report<'_> {
    fn passed(&self) -> bool {
        self.outcome == Outcome::Passed
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use bevy::app::AppExit;
    use ftlproxy_plan::step::{Captured, check_output};
    use ftlproxy_plan::{Action, Identity, Plan, Values};
    use ftlproxy_render_support::report::{exit_of, to_json};

    use super::*;
    use crate::shadow::tests::shown;

    fn every_feature() -> SolariFeatures {
        SolariFeatures::of(SolariPlugins::required_wgpu_features())
    }

    fn no_feature() -> SolariFeatures {
        SolariFeatures::of(WgpuFeatures::empty())
    }

    fn with_shadow() -> Vec<Measured> {
        shown([0; 3], [197; 3])
    }

    fn captured(image: PathBuf, probes: Vec<Measured>) -> End {
        End::Captured { image, probes }
    }

    fn outcome(device_type: wgpu::DeviceType, features: &SolariFeatures, end: &End) -> Outcome {
        Checks::of(device_type, features, end).outcome()
    }

    const GPU: wgpu::DeviceType = wgpu::DeviceType::DiscreteGpu;

    #[test]
    fn a_device_without_a_feature_of_solari_has_incomplete_features() {
        let required = SolariPlugins::required_wgpu_features();
        assert!(SolariFeatures::of(required | WgpuFeatures::SHADER_F64).complete());
        let without_ray_queries = required.difference(WgpuFeatures::EXPERIMENTAL_RAY_QUERY);
        assert!(!SolariFeatures::of(without_ray_queries).complete());
    }

    #[test]
    fn a_written_frame_with_the_shadow_on_a_gpu_with_every_feature_passes() {
        let end = captured(PathBuf::from("/out/solari.png"), with_shadow());
        assert_eq!(outcome(GPU, &every_feature(), &end), Outcome::Passed);
    }

    #[test]
    fn a_software_adapter_fails_with_or_without_the_features_of_solari() {
        let cpu = wgpu::DeviceType::Cpu;
        let end = captured(PathBuf::from("/out/solari.png"), with_shadow());
        assert_eq!(outcome(cpu, &every_feature(), &end), Outcome::Failed);
        assert_eq!(
            outcome(cpu, &no_feature(), &End::MissingFeatures),
            Outcome::Failed
        );
    }

    #[test]
    fn a_gpu_without_a_feature_of_solari_is_unsupported() {
        let checks = Checks::of(GPU, &no_feature(), &End::MissingFeatures);
        assert_eq!(
            checks.by_check().map(|(_, status)| status),
            [
                CheckStatus::Passed,
                CheckStatus::Failed,
                CheckStatus::NotDetermined,
                CheckStatus::NotDetermined,
            ]
        );
        assert_eq!(checks.outcome(), Outcome::Unsupported);
    }

    #[test]
    fn a_frame_without_the_shadow_an_unwritten_image_or_a_render_error_fails() {
        let unshadowed = captured(PathBuf::from("/out/solari.png"), shown([197; 3], [197; 3]));
        let not_written = End::ImageNotWritten {
            failure: FrameError::NoData,
            probes: with_shadow(),
        };
        let render_error = End::RenderError {
            kind: RenderErrorKind::DeviceLost,
            description: String::new(),
        };
        for end in [unshadowed, not_written, render_error] {
            assert_eq!(outcome(GPU, &every_feature(), &end), Outcome::Failed);
        }
    }

    fn plan_failures(identity: &Identity, features: &SolariFeatures, end: &End) -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/plans/solari.toml");
        let plan = Plan::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        let step = (plan.steps.into_iter())
            .find(|step| step.name == "Solari on Vulkan")
            .unwrap();
        let Action::Run(run) = step.fill(&Values::default()).unwrap().action else {
            panic!("{}: the probe does not run as a command", path.display());
        };
        let mut info = wgpu::AdapterInfo::new(GPU, wgpu::Backend::Vulkan);
        info.vendor = u32::from(identity.vendor);
        info.device = u32::from(identity.device);
        let adapter = Adapter::detect(&info, "ftlproxy-solari-probe");
        let report = Report::of(adapter, info.device_type, features, end);
        let status = match exit_of(&report) {
            AppExit::Success => 0,
            AppExit::Error(code) => i32::from(code.get()),
        };
        let captured = Captured {
            status: Some(status),
            stdout: to_json(&report),
            stderr: String::new(),
        };
        check_output(&run, Some(identity), &captured)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn the_report_of_a_passed_run_satisfies_the_plan_and_that_of_another_run_does_not() {
        let b580 = Identity {
            vendor: 0x8086,
            device: 0xe20b,
            revision: 0,
            class: 0x0003_0000,
            subsystem_vendor: 0,
            subsystem_device: 0,
            driver: "xe".to_owned(),
            driver_desc: "Intel Xe2 Graphics".to_owned(),
            driver_major: 1,
            driver_minor: 1,
            driver_patch: 0,
        };
        let image = std::env::temp_dir().join("ftlproxy-solari-probe-plan.png");
        fs::write(&image, []).unwrap();
        let passed = captured(image.clone(), with_shadow());
        let failures = plan_failures(&b580, &every_feature(), &passed);
        assert!(failures.is_empty(), "{failures:?}");

        let unshadowed = captured(image, shown([197; 3], [197; 3]));
        let none = Vec::<String>::new();
        assert_ne!(plan_failures(&b580, &every_feature(), &unshadowed), none);
        assert_ne!(
            plan_failures(&b580, &no_feature(), &End::MissingFeatures),
            none
        );
    }
}
