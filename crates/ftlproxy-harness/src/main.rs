// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod around;
mod artifact;
mod batch;
mod booted;
mod child_connection;
mod console;
mod engines;
mod evidence;
mod guest;
mod guests;
mod interrupts;
mod judge;
mod next_step;
mod qemu;
mod qmp;
mod relay;
mod report;
mod run;
mod sockets;
mod transport;

use std::env;
use std::error::Error;
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ftlproxy_report::{NextStep, print_failure};

use crate::batch::{CheckBatch, GpuCheck, RunPlans};
use crate::console::Outcome;
use crate::report::Report;
use crate::run::Run;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Boots a guest that loads a module and runs a plan, and judges the run.
    Run(Run),
    /// Runs each plan in a guest of its own on the QEMU of a batch on the host, with the module of
    /// the kernel, and collects the evidence of each run into a new batch directory without a
    /// verdict.
    RunPlans(RunPlans),
    /// Judges each run of a batch that ran, and prints the outcome of each.
    CheckBatch(CheckBatch),
    /// Runs the batches of the declaration of the GPU check on one GPU of the host and judges
    /// them, with every file that it writes in one new directory in the working directory.
    GpuCheck(GpuCheck),
    /// Writes a dark HTML page with the evidence of the runs of batches judged by `check-batch`.
    Report(Report),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Commands::Run(run) => exit_code(run.run()),
        Commands::RunPlans(plans) => exit_code(plans.run()),
        Commands::CheckBatch(check) => exit_code(check.check()),
        Commands::GpuCheck(check) => exit_code(check.run()),
        Commands::Report(report) => exit_code(report.write().map(|()| Outcome::Passed)),
    }
}

fn exit_code(ran: Result<Outcome, impl Error + NextStep>) -> ExitCode {
    match ran {
        Ok(outcome) => ExitCode::from(outcome.exit_status()),
        Err(failure) => {
            print_failure(program_name(), &failure);
            ExitCode::from(2)
        }
    }
}

pub(crate) fn program_name() -> String {
    let started_as = env::args_os().next();
    let file_name = started_as
        .as_deref()
        .map(Path::new)
        .and_then(Path::file_name);
    file_name.map_or_else(
        || env!("CARGO_BIN_NAME").to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}
