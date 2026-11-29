// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use ftlproxy_exec_local::WakeSignal;
use ftlproxy_report::print_failure;

use self_test::SelfTestFailed;

mod self_test;

/// Runs one batch on the GPU through the executor of the host service, stores through userptr
/// binds of pages of a memfd and into an object in VRAM that it maps through the render node,
/// times a write, a read and a read of changes of an object in system memory and of one in VRAM,
/// and prints the result of each step. Fails at the first step that fails.
#[derive(Parser)]
#[command(about)]
struct Cli {
    /// The render node, of the xe driver.
    #[arg(long)]
    render: PathBuf,
    /// The directory of the log.
    #[arg(long)]
    log_dir: PathBuf,
    /// The engine class that the batch runs on.
    #[arg(long, value_enum, default_value = "render")]
    engine: self_test::Engine,
    /// The PAT index that the objects are bound with, instead of the one of cached memory that is
    /// coherent between the GPU and the CPU, which the quirk table of xe has for the device.
    #[arg(long)]
    pat_index: Option<u16>,
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_failure("ftlproxy-xe-self-test", &error);
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<(), SelfTestFailed> {
    let wake = WakeSignal::install().map_err(SelfTestFailed::SignalHandlerInstallFailed)?;
    self_test::run(&cli.render, wake, &cli.log_dir, cli.engine, cli.pat_index)
}
