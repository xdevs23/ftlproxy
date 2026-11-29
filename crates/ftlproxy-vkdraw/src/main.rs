// SPDX-License-Identifier: GPL-3.0-only

mod barrier;
mod capture;
mod draw;
mod picture;
mod pipeline;
mod present;
mod render;
mod report;
mod scene;
mod texture;

use std::ffi::CStr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ftlproxy_report::{exit, write};
use report::Report;

const APPLICATION: &CStr = c"ftlproxy-vkdraw";

#[derive(Parser)]
#[command(about = "Draws a scene with a Vulkan graphics pipeline and checks its pixels")]
struct Cli {
    /// A file to write the report to as well, beside standard output
    #[arg(long, global = true)]
    report: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Draws the scene on an image and writes the pixels that the GPU drew as a PNG file
    Draw {
        #[arg(long)]
        output: PathBuf,
    },
    /// Draws frames of the scene on the images of a swapchain on a headless surface and presents
    /// them
    Present {
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..))]
        frames: u32,
        /// Turns on the screenshot layer of Mesa and compares the presented frames that it writes
        /// into the `output_dir` of `VK_LAYER_MESA_SCREENSHOT_CONFIG`
        #[arg(long)]
        capture: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut report = Report::default();
    let ran = match &cli.command {
        Command::Draw { output } => draw::run(output, &mut report),
        Command::Present { frames, capture } => present::run(*frames, *capture, &mut report),
    };
    report.failed = ran.err();
    let written = (cli.report.as_deref()).map_or(Ok(()), |path| {
        write(&report, path).map_err(|error| (path, error))
    });
    let status = exit(&report);
    match written {
        Ok(()) => status,
        Err((path, error)) => {
            eprintln!("ftlproxy-vkdraw: writing {}: {error}", path.display());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_present_run_takes_at_least_one_frame_and_the_report_follows_any_command() {
        let parse =
            |arguments: &[&str]| Cli::try_parse_from([&["ftlproxy-vkdraw"], arguments].concat());
        assert!(parse(&["present", "--frames", "0"]).is_err());
        assert!(parse(&["present", "--frames", "3", "--capture"]).is_ok());
        assert!(parse(&["present", "--capture", "--report", "/out/capture.json"]).is_ok());
        assert!(parse(&["draw"]).is_err());
    }
}
