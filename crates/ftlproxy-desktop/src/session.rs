// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};
use std::{error, fmt, fs, io};

use clap::Args;

use crate::capture::{CaptureError, Recorder, Screenshot};
use crate::client::{Client, WatchError};
use crate::compositor::{self, Compositor, CompositorError};
use crate::input::{Input, InputError};
use crate::report::{Capture, CapturedState, Report, Step};
use crate::scene::{Action, Pixel, Size, State};

#[derive(Args)]
pub(crate) struct Arguments {
    /// The render node of the GPU that the compositor renders on.
    #[arg(long)]
    render_node: PathBuf,
    /// The directory of the screenshots, the recording, and the configuration and the logs of the
    /// programs.
    #[arg(long)]
    out: PathBuf,
}

fn click_pixel_with_marker_square_inside(window: Size) -> Pixel {
    Pixel {
        x: window.width * 3 / 4,
        y: window.height / 2,
    }
}

fn inputs_for_window(size: Size) -> [Action; 2] {
    let at = click_pixel_with_marker_square_inside(size);
    [Action::Key, Action::Click { at }]
}

pub(crate) fn run(arguments: &Arguments, report: &mut Report) -> Result<(), SessionError> {
    let out = &arguments.out;
    fs::create_dir_all(out).map_err(|source| SessionError::CreateOut {
        path: out.clone(),
        source,
    })?;
    let compositor =
        Compositor::start(&arguments.render_node, out).map_err(SessionError::StartCompositor)?;
    report.compositor = Some(compositor.report());
    let socket = &compositor.socket;
    let mut input = Input::connect(socket).map_err(SessionError::ConnectInput)?;
    let recorder = Recorder::start(socket, out).map_err(SessionError::StartRecording)?;
    let mut client =
        Client::start(socket, out.join("client.log")).map_err(SessionError::StartClient)?;
    let size = client
        .wait_for_window()
        .map_err(SessionError::WaitForWindow)?;
    report.window = Some(size);
    report.outputs = compositor
        .inspect()
        .map_err(SessionError::InspectCompositor)?;
    report.capture = Some(Capture::Offscreen);
    let mut state = State::default();
    report
        .states
        .push(capture(socket, out, None, &state, size)?);
    for action in inputs_for_window(size) {
        let previous = state.clone();
        action.apply(&mut state);
        (input.send(action, compositor::OUTPUT_SIZE)).map_err(SessionError::SendInput)?;
        (client.wait_for(&previous, &state, size)).map_err(SessionError::WaitForState)?;
        report
            .states
            .push(capture(socket, out, Some(action), &state, size)?);
    }
    let recording = recorder.stop(out, report.states.len());
    report.recording = Some(recording.map_err(SessionError::StopRecording)?);
    compositor.stop().map_err(SessionError::StopCompositor)?;
    client.end().map_err(SessionError::StopClient)
}

fn capture(
    socket: &Path,
    out: &Path,
    input: Option<Action>,
    state: &State,
    size: Size,
) -> Result<CapturedState, SessionError> {
    let name = input.map_or("start", Action::name);
    let path = out.join(format!("{name}.png"));
    let log = out.join(format!("grim-{name}.log"));
    let screenshot = Screenshot::take(socket, &path, log).map_err(SessionError::Screenshot)?;
    let comparison = (screenshot.compare(state, size)).map_err(SessionError::Screenshot)?;
    Ok(CapturedState {
        input,
        state: state.clone(),
        screenshot: path,
        comparison,
    })
}

#[derive(Debug)]
pub(crate) enum SessionError {
    CreateOut { path: PathBuf, source: io::Error },
    StartCompositor(CompositorError),
    ConnectInput(InputError),
    StartRecording(CaptureError),
    StartClient(WatchError),
    WaitForWindow(WatchError),
    InspectCompositor(CompositorError),
    SendInput(InputError),
    WaitForState(WatchError),
    Screenshot(CaptureError),
    StopRecording(CaptureError),
    StopCompositor(CompositorError),
    StopClient(WatchError),
}

impl SessionError {
    pub(crate) fn step(&self) -> Step {
        match self {
            SessionError::CreateOut { .. } => Step::Output,
            SessionError::StartCompositor(_) | SessionError::InspectCompositor(_) => {
                Step::Compositor
            }
            SessionError::ConnectInput(_) | SessionError::SendInput(_) => Step::Input,
            SessionError::StartRecording(_) | SessionError::StopRecording(_) => Step::Recording,
            SessionError::StartClient(_)
            | SessionError::WaitForWindow(_)
            | SessionError::WaitForState(_) => Step::Client,
            SessionError::Screenshot(_) => Step::Screenshot,
            SessionError::StopCompositor(_) | SessionError::StopClient(_) => Step::Stop,
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::CreateOut { path, source } => {
                write!(f, "create {}: {source}", path.display())
            }
            SessionError::StartCompositor(error)
            | SessionError::InspectCompositor(error)
            | SessionError::StopCompositor(error) => error.fmt(f),
            SessionError::ConnectInput(error) | SessionError::SendInput(error) => error.fmt(f),
            SessionError::StartRecording(error)
            | SessionError::Screenshot(error)
            | SessionError::StopRecording(error) => error.fmt(f),
            SessionError::StartClient(error)
            | SessionError::WaitForWindow(error)
            | SessionError::WaitForState(error)
            | SessionError::StopClient(error) => error.fmt(f),
        }
    }
}

impl error::Error for SessionError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            SessionError::CreateOut { source, .. } => Some(source),
            SessionError::StartCompositor(error)
            | SessionError::InspectCompositor(error)
            | SessionError::StopCompositor(error) => Some(error),
            SessionError::ConnectInput(error) | SessionError::SendInput(error) => Some(error),
            SessionError::StartRecording(error)
            | SessionError::Screenshot(error)
            | SessionError::StopRecording(error) => Some(error),
            SessionError::StartClient(error)
            | SessionError::WaitForWindow(error)
            | SessionError::WaitForState(error)
            | SessionError::StopClient(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::OUTPUT_SIZE;

    #[test]
    fn every_input_changes_the_window() {
        let mut state = State::default();
        for action in inputs_for_window(OUTPUT_SIZE) {
            let before = state.pixels(OUTPUT_SIZE);
            action.apply(&mut state);
            assert_ne!(state.pixels(OUTPUT_SIZE), before, "{action:?}");
        }
    }
}
