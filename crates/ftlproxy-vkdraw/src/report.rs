// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_report::{NextStep, Outcome};
use ftlproxy_vulkan::Gpu;
use serde::Serialize;

use crate::picture::{Compared, Picture};
use crate::render::ColorFormat;
use crate::scene::{self, SIZE};

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub device: Option<Gpu>,
    pub target: Option<Target>,
    pub frames: Vec<Frame>,
    pub failed: Option<Failed>,
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        self.failed.is_none() && !self.frames.is_empty() && self.frames.iter().all(Frame::matched)
    }
}

impl Report {
    pub(crate) fn record_drawn(&mut self, index: u32, drawn: &Picture) -> Result<(), Failed> {
        let compared = (drawn.compare(&scene::reference(index)))
            .map_err(|error| Failed::of_error(Step::Compare, None, &error))?;
        self.frames.push(Frame {
            index,
            drawn: compared,
            captured: None,
        });
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct Target {
    pub width: u32,
    pub height: u32,
    pub format: ColorFormat,
}

impl Target {
    pub(crate) fn of(format: ColorFormat) -> Target {
        Target {
            width: SIZE.into(),
            height: SIZE.into(),
            format,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Frame {
    pub index: u32,
    pub drawn: Compared,
    pub captured: Option<Compared>,
}

impl Frame {
    fn matched(&self) -> bool {
        self.drawn.matched() && self.captured.as_ref().is_none_or(Compared::matched)
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    Surface,
    Swapchain,
    Pipeline,
    Upload,
    Draw,
    Present,
    Output,
    Capture,
    Compare,
    #[serde(untagged)]
    Vulkan(ftlproxy_vulkan::Step),
}

impl Step {
    pub(crate) const RESOURCES: Step = Step::Vulkan(ftlproxy_vulkan::Step::Resources);
}

impl From<ftlproxy_vulkan::Step> for Step {
    fn from(step: ftlproxy_vulkan::Step) -> Step {
        Step::Vulkan(step)
    }
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Surface => {
                "check that the Vulkan driver offers VK_EXT_headless_surface, and the error of the \
                 call that failed"
            }
            Step::Swapchain => {
                "check the error, which shows what the headless surface does not offer for the \
                 swapchain"
            }
            Step::Pipeline => {
                "check the error, which shows whether the device lacks the depth format or does \
                 not take the SPIR-V of the shaders of the crate"
            }
            Step::Upload | Step::Draw => {
                "check the kernel log and the relay log for an EXEC call that failed, and the \
                 kernel log for a hang or a reset of the GPU"
            }
            Step::Present => {
                "check the kernel log for an error of the GPU driver while a frame was acquired or \
                 presented"
            }
            Step::Output => "check that the directory of --output can be written",
            Step::Capture => {
                "check that VK_LAYER_MESA_SCREENSHOT_CONFIG has frames=all and an output_dir, and \
                 the PNG files of the layer in that directory"
            }
            Step::Compare => {
                "report a fault of ftlproxy-vkdraw: a picture of a frame has another size than its \
                 reference"
            }
            Step::Vulkan(step) => step.next_step(),
        }
    }
}

pub(crate) type Failed = ftlproxy_vulkan::Failed<Step>;

#[cfg(test)]
mod tests {
    use super::*;

    fn compared(mismatches: usize) -> Compared {
        let mut got = Picture::filled(2, 1, [0; 4]);
        if mismatches > 0 {
            got.set(0, 0, [9; 4]);
        }
        got.compare(&Picture::filled(2, 1, [0; 4])).unwrap()
    }

    fn frame(drawn: usize, captured: Option<usize>) -> Frame {
        Frame {
            index: 0,
            drawn: compared(drawn),
            captured: captured.map(compared),
        }
    }

    fn report(frames: Vec<Frame>) -> Report {
        Report {
            frames,
            ..Default::default()
        }
    }

    #[test]
    fn a_run_passes_when_every_frame_matches_as_drawn_and_as_captured() {
        assert!(report(vec![frame(0, None), frame(0, Some(0))]).passed());
    }

    #[test]
    fn a_run_without_a_frame_does_not_pass() {
        assert!(!report(Vec::new()).passed());
    }

    #[test]
    fn a_run_fails_for_a_frame_that_differs_as_drawn_or_as_captured() {
        assert!(!report(vec![frame(0, None), frame(1, None)]).passed());
        assert!(!report(vec![frame(0, Some(1))]).passed());
    }

    #[test]
    fn a_run_fails_after_a_failed_step() {
        let mut failed = report(vec![frame(0, None)]);
        failed.failed = Some(Failed::found(Step::Present, &"no"));
        assert!(!failed.passed());
    }

    #[test]
    fn a_drawn_frame_is_compared_with_the_reference_of_its_index() {
        let mut report = Report::default();
        assert!(report.record_drawn(1, &scene::reference(1)).is_ok());
        assert!(report.record_drawn(2, &scene::reference(1)).is_ok());
        assert!(report.frames[0].drawn.matched());
        assert!(!report.frames[1].drawn.matched());
        let small = Picture::filled(1, 1, [0; 4]);
        assert!(report.record_drawn(3, &small).is_err());
    }

    #[test]
    fn the_format_and_a_step_of_the_vulkan_objects_are_written_by_their_names() {
        let target = serde_json::to_value(Target::of(ColorFormat::Bgra)).unwrap();
        assert_eq!(target["format"], "B8G8R8A8_UNORM");
        let step = serde_json::to_value(Step::from(ftlproxy_vulkan::Step::Resources)).unwrap();
        assert_eq!(step, "resources");
    }
}
