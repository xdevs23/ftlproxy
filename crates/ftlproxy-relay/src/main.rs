// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use ftlproxy_relay::{NoHooks, Options};

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

fn main() -> ExitCode {
    ftlproxy_relay::run(&Cli::parse().options, &NoHooks)
}
