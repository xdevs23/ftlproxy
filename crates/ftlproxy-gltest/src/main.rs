// SPDX-License-Identifier: GPL-3.0-only

#![deny(clippy::multiple_unsafe_ops_per_block)]
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use ftlproxy_compute::Checked;
use ftlproxy_gltest::egl::{self, CurrentGl, Surfaceless};
use ftlproxy_gltest::error::GlTestError;
use ftlproxy_gltest::pci;
use ftlproxy_gltest::render;
use ftlproxy_gltest::report::{Gpu, Report};
use ftlproxy_gltest::scene::{self, Image, Pixel};
use ftlproxy_report::{exit, write};

const IMAGE_FILE: &str = "fbo.png";
const REPORT_FILE: &str = "result.json";

#[derive(Parser)]
#[command(about)]
struct Cli {
    /// The directory for the image and the report, created by the tool.
    #[arg(long)]
    output: PathBuf,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut report = Report::default();
    let image = run(&mut report);
    if let Err(error) = save(&cli.output, image.as_ref(), &mut report) {
        report.failed.push(error.into());
    }
    exit(&report)
}

fn run(report: &mut Report) -> Option<Image> {
    let Report {
        device,
        checked,
        failed,
    } = report;
    let (surfaceless, gpu) = match open(device) {
        Ok(opened) => opened,
        Err(error) => {
            failed.push(error.into());
            return None;
        }
    };
    let rendered = render_and_check(&surfaceless.load_gl(), gpu, checked);
    let closed = surfaceless.close();
    let image = match rendered {
        Ok(image) => Some(image),
        Err(error) => {
            failed.push(error.into());
            None
        }
    };
    if let Err(error) = closed {
        failed.push(error.into());
    }
    image
}

fn open(device: &mut Option<Gpu>) -> Result<(Surfaceless, &mut Gpu), GlTestError> {
    let display = egl::Display::open()?;
    let function = pci::of_render_node(&display.render_node()?)?;
    let gpu = device.insert(Gpu { function, gl: None });
    Ok((display.create_context()?, gpu))
}

fn render_and_check(
    gl: &CurrentGl<'_>,
    gpu: &mut Gpu,
    checked: &mut Option<Checked<Pixel, [u8; 4]>>,
) -> Result<Image, GlTestError> {
    gpu.gl = Some(render::describe(gl));
    let image = render::render(gl)?;
    *checked = Some(scene::check(&image, &scene::reference()));
    Ok(image)
}

fn save(output: &Path, image: Option<&Image>, report: &mut Report) -> Result<(), GlTestError> {
    fs::create_dir_all(output).map_err(GlTestError::CreateOutput)?;
    if let Some(image) = image
        && let Err(error) = image.write_png(&output.join(IMAGE_FILE))
    {
        report.failed.push(GlTestError::WriteImage(error).into());
    }
    write(report, &output.join(REPORT_FILE)).map_err(GlTestError::WriteReport)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Written {
        failed: Vec<WrittenFailure>,
    }

    #[derive(Deserialize)]
    struct WrittenFailure {
        step: String,
    }

    fn failed_steps(output: &Path) -> Vec<String> {
        let text = fs::read_to_string(output.join(REPORT_FILE)).unwrap();
        let written: Written = serde_json::from_str(&text).unwrap();
        (written.failed.into_iter())
            .map(|failure| failure.step)
            .collect()
    }

    #[test]
    fn the_report_file_lists_a_failed_step_without_an_image() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("nested");
        let mut report = Report::default();
        report.failed.push(GlTestError::MissingConfig.into());
        save(&output, None, &mut report).unwrap();
        assert_eq!(failed_steps(&output), ["config"]);
        assert!(!output.join(IMAGE_FILE).exists());
    }

    #[test]
    fn a_failed_image_goes_into_the_report_file() {
        let directory = tempfile::tempdir().unwrap();
        let image_file_taken_by_directory = directory.path().join(IMAGE_FILE);
        fs::create_dir(image_file_taken_by_directory).unwrap();
        let mut report = Report::default();
        save(directory.path(), Some(&scene::reference()), &mut report).unwrap();
        assert_eq!(failed_steps(directory.path()), ["write"]);
    }
}
