// SPDX-License-Identifier: GPL-3.0-only

use bevy::prelude::{Message, Resource};

use crate::pipeline::FailedPipeline;
use crate::report::End;

#[derive(Resource, Default)]
pub(crate) enum Run {
    #[default]
    Preparing,
    Capturing,
    Ended(End),
}

impl Run {
    pub(crate) fn end(&mut self, end: End) {
        if !matches!(self, Run::Ended(_)) {
            *self = Run::Ended(end);
        }
    }

    pub(crate) fn advance(&mut self, prepared: &Prepared) -> bool {
        match (&*self, prepared) {
            (Run::Ended(_), _) | (Run::Capturing, Prepared::Scene) => false,
            (Run::Preparing, Prepared::Scene) => {
                *self = Run::Capturing;
                true
            }
            (Run::Preparing | Run::Capturing, Prepared::Failed(pipelines)) => {
                let pipelines = pipelines.clone();
                self.end(End::PipelinesFailed { pipelines });
                false
            }
        }
    }
}

#[derive(Message)]
pub(crate) enum Prepared {
    Scene,
    Failed(Vec<FailedPipeline>),
}

pub(crate) struct Progress {
    pub failed: Vec<FailedPipeline>,
    pub pipelines_waiting: bool,
    pub scene_on_gpu: bool,
    pub scene_bound: bool,
}

impl Progress {
    pub(crate) fn prepared(self) -> Option<Prepared> {
        if !self.failed.is_empty() {
            Some(Prepared::Failed(self.failed))
        } else if !self.pipelines_waiting && self.scene_on_gpu && self.scene_bound {
            Some(Prepared::Scene)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::render::error_handler::{ErrorType, RenderError};

    use super::*;
    use crate::pipeline::tests::failed;

    fn complete() -> Progress {
        Progress {
            failed: Vec::new(),
            pipelines_waiting: false,
            scene_on_gpu: true,
            scene_bound: true,
        }
    }

    #[test]
    fn the_scene_is_prepared_once_nothing_waits_and_everything_is_on_the_gpu_and_bound() {
        assert!(matches!(complete().prepared(), Some(Prepared::Scene)));
        let incomplete = [
            Progress {
                pipelines_waiting: true,
                ..complete()
            },
            Progress {
                scene_on_gpu: false,
                ..complete()
            },
            Progress {
                scene_bound: false,
                ..complete()
            },
        ];
        for progress in incomplete {
            assert!(progress.prepared().is_none());
        }
    }

    #[test]
    fn a_failed_pipeline_is_prepared_as_a_failure_also_while_others_wait() {
        let failures = [
            Progress {
                failed: vec![failed("lighting")],
                ..complete()
            },
            Progress {
                failed: vec![failed("lighting")],
                pipelines_waiting: true,
                scene_bound: false,
                ..complete()
            },
        ];
        for progress in failures {
            assert!(
                matches!(progress.prepared(), Some(Prepared::Failed(pipelines)) if pipelines.len() == 1)
            );
        }
    }

    #[test]
    fn a_prepared_scene_starts_the_capture_once() {
        let mut run = Run::Preparing;
        assert!(run.advance(&Prepared::Scene));
        assert!(matches!(run, Run::Capturing));
        assert!(!run.advance(&Prepared::Scene));
        assert!(matches!(run, Run::Capturing));
    }

    #[test]
    fn a_failed_pipeline_ends_a_run_that_prepares_or_captures() {
        for mut run in [Run::Preparing, Run::Capturing] {
            assert!(!run.advance(&Prepared::Failed(vec![failed("lighting")])));
            assert!(matches!(run, Run::Ended(End::PipelinesFailed { .. })));
        }
    }

    #[test]
    fn a_run_ends_for_the_first_reason_only() {
        let mut run = Run::Capturing;
        let lost = RenderError {
            ty: ErrorType::DeviceLost,
            description: "the device is lost".to_owned(),
            source: None,
        };
        run.end(End::from(&lost));
        assert!(matches!(
            &run,
            Run::Ended(End::RenderError { description, .. }) if description == "the device is lost"
        ));
        run.end(End::MissingFeatures);
        assert!(!run.advance(&Prepared::Failed(vec![failed("lighting")])));
        assert!(!run.advance(&Prepared::Scene));
        assert!(matches!(run, Run::Ended(End::RenderError { .. })));
    }
}
