// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ftlproxy_causes::{NextStep, failure_line};
use time::OffsetDateTime;

use crate::event::{Event, Record};
use crate::level::Level;

#[cfg(test)]
mod tests;

pub struct Log {
    sink: Sink,
    first_write_error: OnceLock<Arc<io::Error>>,
}

enum Sink {
    File { path: PathBuf, file: Mutex<File> },
    StderrLifecycle,
}

impl Sink {
    fn keeps(&self, level: Level) -> bool {
        match self {
            Sink::File { .. } => true,
            Sink::StderrLifecycle => level == Level::Lifecycle,
        }
    }

    fn write_line(&self, line: &[u8]) -> io::Result<()> {
        match self {
            Sink::File { file, .. } => file
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write_all(line),
            Sink::StderrLifecycle => io::stderr().lock().write_all(line),
        }
    }

    fn report_failure(&self, incomplete: &LogIncomplete) {
        match self {
            Sink::File { .. } => eprintln!("{}", failure_line(incomplete)),
            Sink::StderrLifecycle => {}
        }
    }
}

pub struct LogFile {
    log: Arc<Log>,
    path: PathBuf,
}

impl LogFile {
    /// # Errors
    ///
    /// Fails when the file cannot be created.
    pub fn create(dir: &Path, program: &str) -> io::Result<LogFile> {
        fs::create_dir_all(dir)?;
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let path = dir.join(format!("{program}-{seconds}-{}.jsonl", std::process::id()));
        let file = File::create_new(&path)?;
        let log = Log::writing_to(Sink::File {
            path: path.clone(),
            file: Mutex::new(file),
        });
        Ok(LogFile {
            log: Arc::new(log),
            path,
        })
    }

    #[must_use]
    pub fn log(&self) -> &Arc<Log> {
        &self.log
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl fmt::Display for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.destination().fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogDestination {
    File(PathBuf),
    StandardError,
}

impl fmt::Display for LogDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogDestination::File(path) => path.display().fmt(f),
            LogDestination::StandardError => f.write_str("standard error"),
        }
    }
}

impl Log {
    #[must_use]
    pub fn lifecycle_on_stderr() -> Log {
        Log::writing_to(Sink::StderrLifecycle)
    }

    fn writing_to(sink: Sink) -> Log {
        Log {
            sink,
            first_write_error: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn keeps(&self, level: Level) -> bool {
        self.sink.keeps(level)
    }

    pub fn write(&self, event: Event) {
        if !self.keeps(event.level()) {
            return;
        }
        let record = Record {
            time: OffsetDateTime::now_utc(),
            event,
        };
        let written = serde_json::to_string(&record)
            .map_err(io::Error::from)
            .and_then(|mut line| {
                line.push('\n');
                self.sink.write_line(line.as_bytes())
            });
        if let Err(error) = written {
            let error = Arc::new(error);
            if self.first_write_error.set(Arc::clone(&error)).is_ok() {
                self.sink.report_failure(&self.incomplete_by(error));
            }
        }
    }

    #[must_use]
    pub fn destination(&self) -> LogDestination {
        match &self.sink {
            Sink::File { path, .. } => LogDestination::File(path.clone()),
            Sink::StderrLifecycle => LogDestination::StandardError,
        }
    }

    #[must_use]
    pub fn write_failure(&self) -> Option<LogIncomplete> {
        (self.first_write_error.get()).map(|source| self.incomplete_by(Arc::clone(source)))
    }

    fn incomplete_by(&self, source: Arc<io::Error>) -> LogIncomplete {
        LogIncomplete {
            destination: self.destination(),
            source,
        }
    }

    /// # Errors
    ///
    /// Fails when the file cannot be read, or a complete line is not a record.
    pub fn read(path: &Path) -> Result<Vec<Record>, ReadError> {
        let io_error = |source| ReadError::Io {
            path: path.to_owned(),
            source,
        };
        let mut reader = BufReader::new(File::open(path).map_err(io_error)?);
        let mut records = Vec::new();
        let mut line = Vec::new();
        let mut number = 0;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line).map_err(io_error)? == 0 {
                return Ok(records);
            }
            number += 1;
            match serde_json::from_slice(&line) {
                Ok(record) => records.push(record),
                Err(source) if source.is_eof() && !line.ends_with(b"\n") => {}
                Err(source) => {
                    return Err(ReadError::Malformed {
                        path: path.to_owned(),
                        line: number,
                        source,
                    });
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogIncomplete {
    pub destination: LogDestination,
    pub source: Arc<io::Error>,
}

impl fmt::Display for LogIncomplete {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the records written to {} are incomplete",
            self.destination
        )
    }
}

impl std::error::Error for LogIncomplete {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

impl NextStep for LogIncomplete {
    fn next_step(&self) -> &'static str {
        "check that the destination of the log has space left and can be written"
    }
}

#[derive(Debug)]
pub enum ReadError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Malformed {
        path: PathBuf,
        line: usize,
        source: serde_json::Error,
    },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Io { path, .. } => write!(f, "cannot read the log {}", path.display()),
            ReadError::Malformed { path, line, .. } => {
                write!(
                    f,
                    "line {line} of the log {} is not a record",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Io { source, .. } => Some(source),
            ReadError::Malformed { source, .. } => Some(source),
        }
    }
}
