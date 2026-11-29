// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use bevy::prelude::Resource;
use ftlproxy_render_support::adapter::Adapter;
use ftlproxy_render_support::backend::Backend;
use ftlproxy_render_support::check::{self, CheckResult, CheckStatus};
use ftlproxy_render_support::frame::FrameError;
use serde::{Serialize, Serializer};

use crate::probe::Mismatch;
use crate::recorder::FRAMES;
use crate::rules::{DebrisIndex, Outcome, PODS, PodIndex, Round, ShieldIndex};
use crate::script::{self, KeyEvent, SCRIPT, SCRIPT_TICKS};

#[derive(Resource)]
pub(crate) struct ExpectedRounds {
    scripted: Round,
    pub idle: Round,
}

impl ExpectedRounds {
    pub(crate) fn simulate() -> ExpectedRounds {
        ExpectedRounds {
            scripted: script::simulate(&SCRIPT, SCRIPT_TICKS),
            idle: script::simulate(&[], SCRIPT_TICKS),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunEnd {
    Completed,
    FrameUnreadable,
    WriteFailed,
}

impl RunEnd {
    pub(crate) fn of(failure: Option<&FrameError>) -> RunEnd {
        match failure {
            None => RunEnd::Completed,
            Some(FrameError::Format(_) | FrameError::NoData | FrameError::Size { .. }) => {
                RunEnd::FrameUnreadable
            }
            Some(_) => RunEnd::WriteFailed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Check {
    HardwareAdapter,
    RequestedBackend,
    RoundMatchesSimulation,
    InputChangesRound,
    FramesShowRound,
    LastFrameShowsInput,
    FilesWritten,
}

pub(crate) struct Observed<'a> {
    pub end: RunEnd,
    pub device_type: wgpu::DeviceType,
    pub backend: wgpu::Backend,
    pub requested: Backend,
    pub round: &'a Round,
    pub frames: &'a [FrameReport],
    pub idle_mismatches: Option<usize>,
}

pub(crate) fn evaluate(observed: &Observed, expected: &ExpectedRounds) -> Vec<CheckResult<Check>> {
    let completed = observed.end == RunEnd::Completed;
    let of_completed = |passed: bool| {
        if completed {
            CheckStatus::of(passed)
        } else {
            CheckStatus::NotDetermined
        }
    };
    let (round, idle) = (observed.round, &expected.idle);
    let frames_shown = u32::try_from(observed.frames.len()) == Ok(FRAMES)
        && (observed.frames.iter()).all(|frame| frame.mismatches.is_empty());
    let last_frame_shows_input = (observed.idle_mismatches)
        .filter(|_| completed)
        .map_or(CheckStatus::NotDetermined, |mismatches| {
            CheckStatus::of(mismatches > 0)
        });
    let files_written = match observed.end {
        RunEnd::Completed => CheckStatus::Passed,
        RunEnd::WriteFailed => CheckStatus::Failed,
        RunEnd::FrameUnreadable => CheckStatus::NotDetermined,
    };
    check::results([
        (
            Check::HardwareAdapter,
            CheckStatus::of(observed.device_type != wgpu::DeviceType::Cpu),
        ),
        (
            Check::RequestedBackend,
            CheckStatus::of(Backend::try_from(observed.backend) == Ok(observed.requested)),
        ),
        (
            Check::RoundMatchesSimulation,
            of_completed(*round == expected.scripted),
        ),
        (
            Check::InputChangesRound,
            of_completed(round.score() > idle.score() && round.ship() != idle.ship()),
        ),
        (Check::FramesShowRound, of_completed(frames_shown)),
        (Check::LastFrameShowsInput, last_frame_shows_input),
        (Check::FilesWritten, files_written),
    ])
}

#[derive(Serialize)]
pub(crate) struct Report<'a> {
    pub adapter: Adapter,
    pub view: [u32; 2],
    pub ticks_per_second: u32,
    pub capture_every: u32,
    pub input: &'a [KeyEvent],
    pub end: RoundReport,
    pub frames: &'a [FrameReport],
    pub recording: PathBuf,
    pub end_reason: RunEnd,
    pub failure: Option<&'a FrameError>,
    pub checks: Vec<CheckResult<Check>>,
    pub passed: bool,
}

impl ftlproxy_render_support::report::Outcome for Report<'_> {
    fn passed(&self) -> bool {
        self.passed
    }
}

#[derive(Serialize)]
pub(crate) struct FrameReport {
    pub tick: u32,
    pub file: Option<PathBuf>,
    pub mismatches: Vec<Mismatch>,
}

#[derive(Serialize)]
pub(crate) struct RoundReport {
    tick: u32,
    ship: [f32; 2],
    velocity: [f32; 2],
    collected: [bool; PODS.len()],
    shields: u8,
    score: u32,
    outcome: Outcome,
}

impl RoundReport {
    pub(crate) fn of(round: &Round) -> RoundReport {
        RoundReport {
            tick: round.tick(),
            ship: round.ship().to_array(),
            velocity: round.velocity().to_array(),
            collected: PodIndex::all().map(|pod| round.collected(pod)),
            shields: round.shields(),
            score: round.score(),
            outcome: round.outcome(),
        }
    }
}

impl Serialize for Outcome {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Outcome::Playing => "playing",
            Outcome::Won => "won",
            Outcome::Lost => "lost",
        })
    }
}

impl Serialize for PodIndex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        usize::from(*self).serialize(serializer)
    }
}

impl Serialize for ShieldIndex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        usize::from(*self).serialize(serializer)
    }
}

impl Serialize for DebrisIndex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        usize::from(*self).serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::CAPTURE_EVERY;

    #[test]
    fn a_completed_run_of_the_script_passes_every_check() {
        let expected = ExpectedRounds::simulate();
        let frames: Vec<FrameReport> = (0..FRAMES)
            .map(|frame| FrameReport {
                tick: frame * CAPTURE_EVERY,
                file: None,
                mismatches: Vec::new(),
            })
            .collect();
        let observed = Observed {
            end: RunEnd::Completed,
            device_type: wgpu::DeviceType::DiscreteGpu,
            backend: wgpu::Backend::Vulkan,
            requested: Backend::Vulkan,
            round: &expected.scripted,
            frames: &frames,
            idle_mismatches: Some(3),
        };
        assert!(
            evaluate(&observed, &expected)
                .iter()
                .all(CheckResult::passed)
        );
    }

    #[test]
    fn a_run_that_could_not_write_determines_only_the_adapter_and_the_files() {
        let round = Round::new();
        let observed = Observed {
            end: RunEnd::WriteFailed,
            device_type: wgpu::DeviceType::Cpu,
            backend: wgpu::Backend::Gl,
            requested: Backend::Vulkan,
            round: &round,
            frames: &[],
            idle_mismatches: None,
        };
        let checks = evaluate(&observed, &ExpectedRounds::simulate());
        assert_eq!(
            checks.iter().map(|check| check.status).collect::<Vec<_>>(),
            [
                CheckStatus::Failed,
                CheckStatus::Failed,
                CheckStatus::NotDetermined,
                CheckStatus::NotDetermined,
                CheckStatus::NotDetermined,
                CheckStatus::NotDetermined,
                CheckStatus::Failed,
            ]
        );
    }

    #[test]
    fn a_check_is_reported_with_its_status() {
        let reported = [
            (
                CheckStatus::Passed,
                r#"{"check":"last_frame_shows_input","status":"passed"}"#,
            ),
            (
                CheckStatus::Failed,
                r#"{"check":"last_frame_shows_input","status":"failed"}"#,
            ),
            (
                CheckStatus::NotDetermined,
                r#"{"check":"last_frame_shows_input","status":"not_determined"}"#,
            ),
        ];
        for (status, json) in reported {
            let result = CheckResult {
                check: Check::LastFrameShowsInput,
                status,
            };
            assert_eq!(serde_json::to_string(&result).unwrap(), json);
        }
    }
}
