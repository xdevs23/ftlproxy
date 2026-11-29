// SPDX-License-Identifier: GPL-3.0-only

mod engines;

use std::collections::BTreeSet;

use ftlproxy_causes::causes;
use ftlproxy_plan::BootRecord;
use maud::{DOCTYPE, Markup, PreEscaped, html};

use super::{JudgedRun, LinkedArtifact, PlanRuns, RunEvidence, RunLog, RunState};
use crate::artifact::MediaKind;
use crate::batch::PlanWithoutEvidence;
use crate::booted::BootedInputs;
use crate::console::{Finding, Outcome};
use engines::{class_label, engine_work, step_or_plan_label};

const STYLE: &str = include_str!("page.css");

const TITLE: &str = "Test run evidence";

#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    label: &'static str,
    class: &'static str,
}

const PASSED: State = State {
    label: "Passed",
    class: "passed",
};
const INCOMPLETE: State = State {
    label: "Incomplete",
    class: "incomplete",
};
const FAILED: State = State {
    label: "Failed",
    class: "failed",
};

pub(super) fn render(plans: &[PlanRuns]) -> Markup {
    let runs: Vec<&RunEvidence> = plans.iter().flat_map(|plan| &plan.runs).collect();
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (TITLE) }
                style { (PreEscaped(STYLE)) }
            }
            body {
                main {
                    header.page-head {
                        h1 { (TITLE) }
                        (summary(plans.len(), &runs))
                    }
                    nav.overview aria-label="Plans" {
                        @for (index, plan) in plans.iter().enumerate() {
                            (plan_card(index, plan))
                        }
                    }
                    @for (index, plan) in plans.iter().enumerate() {
                        section.plan id=(anchor(index)) {
                            h2 { (plan.plan) }
                            div.runs {
                                @for run in &plan.runs {
                                    (run_card(run))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn summary(plans: usize, runs: &[&RunEvidence]) -> Markup {
    let settings: BTreeSet<String> = (runs.iter().filter_map(|run| judged(&run.state)))
        .flat_map(|run| {
            [
                run.inputs.kernel_name.clone(),
                run.inputs.residency.to_string(),
            ]
        })
        .collect();
    let mut states: Vec<(State, usize)> = Vec::new();
    for state in runs.iter().map(|run| run_state(&run.state)) {
        match states.iter_mut().find(|(counted, _)| *counted == state) {
            Some((_, count)) => *count += 1,
            None => states.push((state, 1)),
        }
    }
    html! {
        div.chips {
            @for setting in &settings {
                span.chip { (setting) }
            }
            span.chip { "Plans " b { (plans) } }
            span.chip { "Runs " b { (runs.len()) } }
            @for (state, count) in &states {
                span.chip.(state.class) { (state.label) " " b { (count) } }
            }
        }
    }
}

fn plan_card(index: usize, plan: &PlanRuns) -> Markup {
    let judged_runs = || plan.runs.iter().filter_map(|run| judged(&run.state));
    let kernels: BTreeSet<&str> = judged_runs()
        .map(|run| run.inputs.kernel_name.as_str())
        .collect();
    let kernels = kernels.into_iter().collect::<Vec<_>>().join(" · ");
    let shown = |kind: MediaKind| {
        (judged_runs().flat_map(|run| &run.files))
            .filter(|file| file.artifact.kind == kind)
            .find_map(|file| Some((file, file.link.as_deref()?)))
    };
    let preview = shown(MediaKind::Image).or_else(|| shown(MediaKind::Video));
    let outcome = Outcome::of_all(plan.runs.iter().map(|run| outcome(&run.state)));
    html! {
        a.card href={ "#" (anchor(index)) } {
            div.thumb {
                @match preview {
                    Some((file, link)) => (thumbnail(file, link)),
                    None => span.empty { "The runs did not write an image" },
                }
            }
            div.card-body {
                div.card-title {
                    span.name { (plan.plan) }
                    @if let Some(outcome) = outcome {
                        @let state = outcome_state(outcome);
                        span.state.(state.class) { (state.label) }
                    }
                }
                @if !kernels.is_empty() {
                    div.metric { (kernels) }
                }
                @if let Some((file, _)) = preview {
                    div.file { (file.artifact.path.to_string_lossy()) }
                }
            }
        }
    }
}

fn run_card(run: &RunEvidence) -> Markup {
    let state = run_state(&run.state);
    html! {
        article.run {
            header.run-head {
                span.state.(state.class) { (state.label) }
                span.batch { (run.batch) }
                @if let Some(judged) = judged(&run.state) {
                    span.time { (format!("{:.1} s", judged.verdict.seconds.total)) }
                }
            }
            @match &run.state {
                RunState::Judged(judged) => (judged_run(judged)),
                RunState::Unreadable(error) => p.reason { (causes(error)) },
                RunState::WithoutEvidence(PlanWithoutEvidence::RunFailed(failure)) => {
                    p.reason { (failure.line()) }
                }
                RunState::WithoutEvidence(PlanWithoutEvidence::NotRun) => {
                    p.reason { "The batch did not run this plan." }
                }
                RunState::WithoutEvidence(PlanWithoutEvidence::NotRunAfterInterrupt) => p.reason {
                    "The batch did not run this plan, since a person interrupted the command that \
                     ran the batch."
                },
            }
            @if !run.logs.is_empty() {
                div.logs {
                    @for log in &run.logs {
                        a href=(log.link) { (log_label(log.log)) }
                    }
                }
            }
        }
    }
}

fn judged_run(run: &JudgedRun) -> Markup {
    let (inputs, verdict) = (&run.inputs, &run.verdict);
    let passed = verdict.steps.iter().filter(|step| step.ok).count();
    let arguments: Vec<String> = (inputs.arguments.iter())
        .map(|argument| format!("{}={}", argument.name, argument.value))
        .collect();
    let pictures: Vec<&LinkedArtifact> = (run.files.iter())
        .filter(|file| matches!(file.artifact.kind, MediaKind::Image | MediaKind::Video))
        .collect();
    html! {
        dl.settings {
            div { dt { "Kernel" } dd { (inputs.kernel_name) } }
            @match &inputs.guest {
                BootedInputs::Test { closure_name, .. } => {
                    div { dt { "Closure" } dd { (closure_name) } }
                }
                BootedInputs::Nixos { nixos_system_name, .. } => {
                    div { dt { "NixOS system" } dd { (nixos_system_name) } }
                }
            }
            div { dt { "Residency" } dd { (inputs.residency.to_string()) } }
            div { dt { "Executor" } dd { (inputs.executor.as_deref().unwrap_or("None")) } }
            div { dt { "Memory" } dd { (inputs.memory_mib.0) " MiB" } }
            div { dt { "CPUs" } dd { (inputs.cpus) } }
            @if !arguments.is_empty() {
                div { dt { "Parameters" } dd { (arguments.join(", ")) } }
            }
        }
        p.steps { (passed) " of " (verdict.steps.len()) " steps passed" }
        @if !verdict.findings.is_empty() {
            ul.findings {
                @for finding in &verdict.findings {
                    li { (finding_line(finding)) }
                }
            }
        }
        (engine_work(verdict.engine_activity.as_ref(), &verdict.steps, &verdict.busy_engines))
        @if !pictures.is_empty() {
            div.media {
                @for file in pictures {
                    figure {
                        @match &file.link {
                            Some(link) => (figure_media(file, link)),
                            None => div.gone { "Missing" },
                        }
                        figcaption { (file.artifact.path.to_string_lossy()) }
                    }
                }
            }
        }
        (files_table(&run.files))
    }
}

fn unit_list_clause(units: &[String], label: &str, none: &str) -> String {
    match units {
        [] => none.to_owned(),
        units => format!("{label}: {}", units.join(", ")),
    }
}

fn finding_line(finding: &Finding) -> String {
    match finding {
        Finding::PlanNotStarted(BootRecord {
            plan,
            failed_units,
            missing_dependencies,
        }) => {
            format!(
                "Plan service never started (load state {}, active state {}, result {}); {}; {}",
                plan.load,
                plan.active,
                plan.result,
                unit_list_clause(failed_units, "failed units", "no unit failed"),
                unit_list_clause(
                    missing_dependencies,
                    "missing dependencies",
                    "systemd finds every unit that the plan service needs"
                ),
            )
        }
        Finding::StepUnrecorded { step } => format!("Step {step}: did not write a record"),
        Finding::StepFailed { step } => format!("Step {step}: failed"),
        Finding::StepRecordedRepeatedly { step, records } => {
            format!("Step {step}: {records} records")
        }
        Finding::StepSkipped(skipped) => {
            let requires: Vec<String> = skipped.requires.iter().map(ToString::to_string).collect();
            format!(
                "Step {}: skipped, requires {}",
                skipped.step,
                requires.join(", ")
            )
        }
        Finding::Emulated => "Device emulated by the executor".into(),
        Finding::UnexpectedRecord { step } => format!("Record of an unknown step: {step}"),
        Finding::FatalLine { line } => format!("Kernel: {line}"),
        Finding::TimedOut => "Guest timed out".into(),
        Finding::Interrupted => "Run ended by a person".into(),
        Finding::VmHalted { state } => format!("VM halted for good: {state}"),
        Finding::QemuExited { status } => format!("QEMU exit status {status}"),
        Finding::QemuSignaled => "QEMU ended by a signal".into(),
        Finding::RelayExited { status } => format!("Relay exit status {status}"),
        Finding::RelaySignaled => "Relay ended by a signal".into(),
        Finding::RelayKilled => "Relay killed at the end of the run".into(),
        Finding::RelayLogUnread => "Relay log not read: the relay was served on a socket".into(),
        Finding::DeniedInRelayLog(denial) => {
            format!("Call {:#x} denied: {}", denial.nr, denial.why)
        }
        Finding::DeniedInHostLog(denial) => {
            format!("Call {:#x} denied by the host: {}", denial.nr, denial.why)
        }
        Finding::SessionMissingFromHostLog { session } => {
            format!("Host log does not show session {session}")
        }
        Finding::EventsMissingFromRelayLog { count } => {
            format!("Relay log is missing {count} expected events")
        }
        Finding::VmNotActedOn => "The harness did not act on the VM around a call".into(),
        Finding::EngineIdle { step, engine } => {
            format!(
                "{}: no work on {}",
                step_or_plan_label(step.as_deref()),
                class_label(*engine)
            )
        }
        Finding::EngineWorkUnknown { step, engine } => format!(
            "{}: work on {} unknown",
            step_or_plan_label(step.as_deref()),
            class_label(*engine)
        ),
    }
}

fn files_table(files: &[LinkedArtifact]) -> Markup {
    html! {
        @if files.is_empty() {
            p.empty { "The run did not write any output file" }
        } @else {
            table.files {
                thead {
                    tr { th { "File" } th { "Kind" } th { "Size" } th { "SHA-256" } }
                }
                tbody {
                    @for file in files {
                        @let path = file.artifact.path.to_string_lossy();
                        tr {
                            td {
                                @match &file.link {
                                    Some(link) => a href=(link) { (path) },
                                    None => { (path) " " span.state.failed { "Missing" } },
                                }
                            }
                            td { (kind_label(file.artifact.kind)) }
                            td.size { (format_size(file.artifact.bytes)) }
                            td { code { (file.artifact.sha256) } }
                        }
                    }
                }
            }
        }
    }
}

fn thumbnail(file: &LinkedArtifact, link: &str) -> Markup {
    html! {
        @if file.artifact.kind == MediaKind::Video {
            video src=(link) preload="metadata" muted {}
        } @else {
            (image(file, link))
        }
    }
}

fn figure_media(file: &LinkedArtifact, link: &str) -> Markup {
    html! {
        @if file.artifact.kind == MediaKind::Video {
            video src=(link) preload="metadata" controls {}
        } @else {
            a href=(link) { (image(file, link)) }
        }
    }
}

fn image(file: &LinkedArtifact, link: &str) -> Markup {
    html! {
        img src=(link) alt=(file.artifact.path.to_string_lossy()) loading="lazy";
    }
}

fn judged(state: &RunState) -> Option<&JudgedRun> {
    match state {
        RunState::Judged(judged) => Some(judged),
        _ => None,
    }
}

fn outcome(state: &RunState) -> Outcome {
    match state {
        RunState::Judged(judged) => judged.verdict.outcome,
        RunState::Unreadable(_) => Outcome::Failed,
        RunState::WithoutEvidence(plan) => plan.outcome(),
    }
}

fn outcome_state(outcome: Outcome) -> State {
    match outcome {
        Outcome::Passed => PASSED,
        Outcome::Incomplete => INCOMPLETE,
        Outcome::Failed => FAILED,
    }
}

fn run_state(state: &RunState) -> State {
    let shown = outcome_state(outcome(state));
    match state {
        RunState::Judged(_) => shown,
        RunState::Unreadable(_) => State {
            label: "Unreadable",
            ..shown
        },
        RunState::WithoutEvidence(plan) => State {
            label: match plan {
                PlanWithoutEvidence::RunFailed(_) => "Not collected",
                PlanWithoutEvidence::NotRun => "Not run",
                PlanWithoutEvidence::NotRunAfterInterrupt => "Interrupted",
            },
            ..shown
        },
    }
}

fn log_label(log: RunLog) -> &'static str {
    match log {
        RunLog::Console => "Console",
        RunLog::Kernel => "Kernel log",
        RunLog::Qemu => "QEMU log",
        RunLog::Relay => "Relay log",
        RunLog::Inputs => "Inputs",
        RunLog::Verdict => "Verdict",
    }
}

fn kind_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "Image",
        MediaKind::Video => "Video",
        MediaKind::Text => "Text",
        MediaKind::Other => "Other",
    }
}

fn anchor(index: usize) -> String {
    format!("plan-{index}")
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut unit = 0;
    let mut scale: u64 = 1;
    while unit + 1 < UNITS.len() && bytes / scale >= 1024 {
        scale *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let tenths = u128::from(bytes) * 10 / u128::from(scale);
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::artifact::Artifact;

    #[test]
    fn a_size_is_shown_in_its_largest_whole_unit() {
        for (bytes, shown) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1536, "1.5 KiB"),
            (5 * 1024 * 1024 - 1, "4.9 MiB"),
            (3 << 40, "3.0 TiB"),
            (u64::MAX, "16777215.9 TiB"),
        ] {
            assert_eq!(format_size(bytes), shown, "{bytes}");
        }
    }

    #[test]
    fn a_file_that_is_gone_is_named_without_a_link() {
        let file = |path: &str, link: Option<&str>| LinkedArtifact {
            artifact: Artifact {
                path: PathBuf::from(path),
                bytes: 5,
                sha256: "ab".repeat(32),
                kind: MediaKind::Image,
            },
            link: link.map(str::to_owned),
        };
        let table = files_table(&[
            file("kept.png", Some("out/kept.png")),
            file("gone.png", None),
        ])
        .into_string();
        assert!(table.contains(r#"href="out/kept.png""#));
        assert!(table.contains("gone.png"));
        assert_eq!(table.matches("href=").count(), 1);
    }
}
