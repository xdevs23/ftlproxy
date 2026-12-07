// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use ftlproxy_build_script::Registrations;
use ftlproxy_causes::print_failure;

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let (Some(crate_dir), None) = (arguments.next(), arguments.next()) else {
        eprintln!(
            "Usage: ftlproxy-registrations-gen <crate directory>. Give the directory of the \
             composing crate, and the source of its registrations goes to standard output."
        );
        return ExitCode::from(2);
    };
    let crate_dir = PathBuf::from(crate_dir);
    match Registrations::discover(&crate_dir) {
        Ok(registrations) => {
            print!("{}", registrations.source());
            ExitCode::SUCCESS
        }
        Err(error) => {
            print_failure(crate_dir.display(), &error);
            ExitCode::FAILURE
        }
    }
}
