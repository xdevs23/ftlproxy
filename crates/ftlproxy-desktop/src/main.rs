// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod capture;
mod client;
mod compositor;
mod drm;
mod input;
mod process;
mod report;
mod scene;
mod session;
mod shm;
mod wayland;

use std::process::ExitCode;

use clap::Parser;
use ftlproxy_report::exit;

use crate::report::{Failed, Report};

#[derive(Parser)]
#[command(about)]
enum Command {
    /// Runs a session and reports it.
    Session(session::Arguments),
    /// Runs the client of a session, which the session starts.
    #[command(hide = true)]
    Client,
}

fn main() -> ExitCode {
    match Command::parse() {
        Command::Session(arguments) => {
            let mut report = Report::default();
            let ran = session::run(&arguments, &mut report);
            report.failed = ran.err().map(|error| Failed::of(error.step(), &error));
            exit(&report)
        }
        Command::Client => match client::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ftlproxy-desktop client: {error}");
                ExitCode::FAILURE
            }
        },
    }
}
