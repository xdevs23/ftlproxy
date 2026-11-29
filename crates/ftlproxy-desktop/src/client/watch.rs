// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::{env, error, fmt};

use super::Event;
use crate::process::{EndError, Exited, Process, join};
use crate::scene::{Size, State};

const PROGRAM: &str = "ftlproxy-desktop client";

pub(crate) struct Client {
    // Declared before the events, so that dropping a client ends the program, and with it the
    // output that the events are read from, before the events are dropped.
    process: Process,
    events: Events,
}

impl Client {
    pub(crate) fn start(socket: &Path, log: PathBuf) -> Result<Client, WatchError> {
        let program = env::current_exe().map_err(WatchError::Locate)?;
        let mut process = Process::spawn(
            PROGRAM,
            log,
            Command::new(program)
                .arg("client")
                .env("WAYLAND_DISPLAY", socket)
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
        )
        .map_err(WatchError::Spawn)?;
        let output =
            (process.child().stdout.take()).expect("the standard output of the client is a pipe");
        Ok(Client {
            process,
            events: Events::new(output),
        })
    }

    pub(crate) fn wait_for_window(&mut self) -> Result<Size, WatchError> {
        let start = State::default();
        self.wait(&start, &start)
    }

    pub(crate) fn wait_for(
        &mut self,
        previous: &State,
        expected: &State,
        size: Size,
    ) -> Result<(), WatchError> {
        let shown = self.wait(previous, expected)?;
        if shown == size {
            Ok(())
        } else {
            Err(WatchError::Resized {
                shown,
                expected: size,
            })
        }
    }

    fn wait(&mut self, previous: &State, expected: &State) -> Result<Size, WatchError> {
        match self.events.wait_for(previous, expected) {
            Ok(size) => Ok(size),
            Err(WaitError::Ended) => {
                let status = self.process.wait().map_err(WatchError::End)?;
                Err(WatchError::Ended {
                    expected: expected.clone(),
                    exited: self.process.exited(status),
                })
            }
            Err(error) => Err(WatchError::Wait(error)),
        }
    }

    pub(crate) fn end(mut self) -> Result<(), WatchError> {
        self.process.end().map_err(WatchError::End)
    }
}

struct Events {
    received: Receiver<serde_json::Result<Event>>,
    reader: Option<JoinHandle<()>>,
    focused: bool,
}

impl Events {
    fn new(output: impl Read + Send + 'static) -> Events {
        let (sender, received) = mpsc::sync_channel(0);
        let reader = thread::spawn(move || {
            let events = serde_json::Deserializer::from_reader(BufReader::new(output)).into_iter();
            for event in events {
                let nothing_waits_for_the_rest = sender.send(event).is_err();
                if nothing_waits_for_the_rest {
                    break;
                }
            }
        });
        Events {
            received,
            reader: Some(reader),
            focused: false,
        }
    }

    fn wait_for(&mut self, previous: &State, expected: &State) -> Result<Size, WaitError> {
        let mut shown = None;
        loop {
            let received = (self.received.recv()).map_err(|_disconnected| WaitError::Ended)?;
            let event = received.map_err(WaitError::Read)?;
            match event {
                Event::Focused => self.focused = true,
                Event::Presented { size, state } if state == *expected => shown = Some(size),
                Event::Presented { state, .. } if state == *previous => {}
                Event::Presented { state, .. } => {
                    return Err(WaitError::UnexpectedState {
                        shown: state,
                        expected: expected.clone(),
                    });
                }
            }
            if let (true, Some(size)) = (self.focused, shown) {
                return Ok(size);
            }
        }
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        for _unread in &self.received {}
        if let Some(reader) = self.reader.take() {
            join(reader);
        }
    }
}

#[derive(Debug)]
pub(crate) enum WaitError {
    Ended,
    Read(serde_json::Error),
    UnexpectedState { shown: State, expected: State },
}

impl fmt::Display for WaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WaitError::Ended => f.write_str("the standard output of the client ended"),
            WaitError::Read(error) => write!(f, "read an event of the client: {error}"),
            WaitError::UnexpectedState { shown, expected } => write!(
                f,
                "the compositor showed {shown:?}, and the session expected {expected:?}"
            ),
        }
    }
}

impl error::Error for WaitError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            WaitError::Read(error) => Some(error),
            WaitError::Ended | WaitError::UnexpectedState { .. } => None,
        }
    }
}

#[derive(Debug)]
pub(crate) enum WatchError {
    Locate(io::Error),
    Spawn(io::Error),
    Wait(WaitError),
    Ended { expected: State, exited: Exited },
    Resized { shown: Size, expected: Size },
    End(EndError),
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WatchError::Locate(error) => write!(f, "find the program of {PROGRAM}: {error}"),
            WatchError::Spawn(error) => write!(f, "start {PROGRAM}: {error}"),
            WatchError::Wait(error) => error.fmt(f),
            WatchError::Ended { expected, exited } => write!(
                f,
                "the client ended before the compositor showed {expected:?}: {exited}"
            ),
            WatchError::Resized { shown, expected } => write!(
                f,
                "the compositor showed the window at {}x{}, and before at {}x{}",
                shown.width, shown.height, expected.width, expected.height
            ),
            WatchError::End(error) => error.fmt(f),
        }
    }
}

impl error::Error for WatchError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            WatchError::Locate(error) | WatchError::Spawn(error) => Some(error),
            WatchError::Wait(error) => Some(error),
            WatchError::Ended { exited, .. } => Some(exited),
            WatchError::End(error) => Some(error),
            WatchError::Resized { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::scene::{Action, Position};

    const SIZE: Size = Size {
        width: 1280,
        height: 720,
    };

    fn read_events(lines: &[String]) -> Events {
        Events::new(Cursor::new(lines.join("\n").into_bytes()))
    }

    fn focused() -> String {
        serde_json::to_string(&Event::Focused).unwrap()
    }

    fn presented(state: &State) -> String {
        let event = Event::Presented {
            size: SIZE,
            state: state.clone(),
        };
        serde_json::to_string(&event).unwrap()
    }

    #[test]
    fn a_state_counts_once_the_window_has_the_focus() {
        let start = State::default();
        let mut keyed = start.clone();
        Action::Key.apply(&mut keyed);
        let mut events = read_events(&[presented(&start), focused(), presented(&keyed)]);
        assert_eq!(events.wait_for(&start, &start).unwrap(), SIZE);
        assert_eq!(events.wait_for(&start, &keyed).unwrap(), SIZE);
        assert!(matches!(
            events.wait_for(&keyed, &keyed),
            Err(WaitError::Ended)
        ));
        let mut events = read_events(&[presented(&start)]);
        assert!(matches!(
            events.wait_for(&start, &start),
            Err(WaitError::Ended)
        ));
    }

    #[test]
    fn a_state_other_than_the_expected_one_fails() {
        let start = State::default();
        let mut clicked = start.clone();
        clicked.click(Position { x: 1.0, y: 2.0 });
        let mut keyed = start.clone();
        Action::Key.apply(&mut keyed);
        let mut events = read_events(&[focused(), presented(&clicked)]);
        assert!(matches!(
            events.wait_for(&start, &keyed),
            Err(WaitError::UnexpectedState { .. })
        ));
        let mut events = read_events(&["{\"event\":".into()]);
        assert!(matches!(
            events.wait_for(&start, &keyed),
            Err(WaitError::Read(_))
        ));
    }
}
