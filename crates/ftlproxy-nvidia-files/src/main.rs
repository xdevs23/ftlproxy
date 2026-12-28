// SPDX-License-Identifier: GPL-3.0-only

use std::fs::OpenOptions;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ftlproxy_report::{exit, print_failure};

use escape::{Escapes, Report};
use failure::Failure;

mod escape;
mod failure;

#[derive(Parser)]
#[command(about)]
struct Cli {
    /// The device file: `/dev/nvidiactl`, or `/dev/nvidia<minor>` of a GPU.
    file: PathBuf,
    #[command(subcommand)]
    call: Call,
}

#[derive(Subcommand)]
enum Call {
    /// Reports the major and the minor number of the device file.
    Numbers,
    /// `NV_ESC_CHECK_VERSION_STR`, which checks strictly that the kernel runs the release of
    /// nvidia-open whose headers the program has.
    Version,
    /// `NV_ESC_CARD_INFO`, which lists the GPUs into room for `room` of them.
    Cards {
        #[arg(long, default_value_t = 1)]
        room: usize,
    },
    /// `NV_ESC_STATUS_CODE`, which reports the status of the GPU at a PCI address.
    Status {
        #[arg(long, default_value_t = 0)]
        domain: u32,
        #[arg(long)]
        bus: u8,
        #[arg(long, default_value_t = 0)]
        slot: u8,
    },
    /// The escape `nr` with `size` zero bytes of parameters.
    Escape {
        #[arg(long)]
        nr: u8,
        #[arg(long)]
        size: usize,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(report) => exit(&report),
        Err(failure) => {
            print_failure(cli.file.display(), &failure);
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<Report, Failure> {
    let file = (OpenOptions::new().read(true).write(true))
        .open(&cli.file)
        .map_err(Failure::Open)?;
    let escapes = Escapes(file.as_fd());
    match cli.call {
        Call::Numbers => file
            .metadata()
            .map(|metadata| Report::numbers(&metadata))
            .map_err(Failure::Open),
        Call::Version => Ok(escapes.version()),
        Call::Cards { room } => escapes.cards(room),
        Call::Status { domain, bus, slot } => Ok(escapes.status(domain, bus, slot)),
        Call::Escape { nr, size } => escapes.zeroed(nr, size),
    }
}
