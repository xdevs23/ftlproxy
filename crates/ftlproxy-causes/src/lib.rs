// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::error::Error;
use std::fmt::Display;
use std::io::{self, Write};
use std::iter;

pub trait NextStep {
    fn next_step(&self) -> &'static str;
}

impl NextStep for Infallible {
    fn next_step(&self) -> &'static str {
        match *self {}
    }
}

#[must_use]
pub fn causes(error: &dyn Error) -> String {
    iter::successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

#[must_use]
pub fn failure_line(failure: &(impl Error + NextStep)) -> String {
    recorded_failure_line(&causes(failure), failure.next_step())
}

/// # Errors
///
/// Fails when `out` cannot be written.
pub fn write_failure(
    out: &mut impl Write,
    subject: impl Display,
    failure: &(impl Error + NextStep),
) -> io::Result<()> {
    writeln!(out, "{subject}: {}", failure_line(failure))
}

/// # Panics
///
/// If standard error cannot be written, as [`eprintln!`] does.
pub fn print_failure(subject: impl Display, failure: &(impl Error + NextStep)) {
    write_failure(&mut io::stderr(), subject, failure).expect("standard error is writable");
}

#[must_use]
pub fn recorded_failure_line(causes: &str, next_step: &str) -> String {
    format!("{causes}. {next_step}")
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use super::*;

    #[derive(Debug)]
    struct Layer {
        text: &'static str,
        cause: Option<Box<Layer>>,
    }

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.text)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.cause.as_deref().map(|cause| cause as _)
        }
    }

    impl NextStep for Layer {
        fn next_step(&self) -> &'static str {
            "check the disk"
        }
    }

    #[test]
    fn every_cause_follows_the_error_that_it_caused() {
        let error = Layer {
            text: "outer",
            cause: Some(Box::new(Layer {
                text: "middle",
                cause: Some(Box::new(Layer {
                    text: "inner",
                    cause: None,
                })),
            })),
        };

        assert_eq!(causes(&error), "outer: middle: inner");
    }

    #[test]
    fn the_next_step_follows_the_error_and_its_causes() {
        let error = Layer {
            text: "outer",
            cause: Some(Box::new(Layer {
                text: "inner",
                cause: None,
            })),
        };

        assert_eq!(failure_line(&error), "outer: inner. check the disk");
    }
}
