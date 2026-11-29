// SPDX-License-Identifier: GPL-3.0-only

mod compare;
mod gpu;
mod layout;
mod output;
mod reference;
mod report;
mod scene;
mod vector;

use std::path::PathBuf;
use std::process::ExitCode;

use ash::vk;
use clap::Parser;
use ftlproxy_report::exit;
use ftlproxy_vulkan::{Gpu, InstanceRequest, PciAddress, load_instance};

use compare::{Image, Sample, Traced, compare};
use output::{HitMap, Hits};
use report::{Failed, Report, Step};
use scene::Scene;

#[derive(Parser)]
#[command(about)]
struct Cli {
    /// The PCI address of the physical device that traces, such as 0000:09:00.0.
    #[arg(long)]
    pci_address: PciAddress,
    /// The directory into which the images and the hits are written, which must exist.
    #[arg(long)]
    output: PathBuf,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut report = Report::default();
    report.failed = run(&cli, &mut report).err();
    exit(&report)
}

fn run(cli: &Cli, report: &mut Report) -> Result<(), Failed> {
    let output = &cli.output;
    let scene = Scene::fixed();
    let reference = reference::render(&scene);
    output::write_image(&output.join("reference.png"), &reference)?;

    let instance = load_instance(c"ftlproxy-vkray", InstanceRequest::default())?;
    let physical = instance.select_physical_device(vk::QueueFlags::COMPUTE, |candidate, _| {
        Ok::<_, Failed>(candidate.facts().pci_address == Some(cli.pci_address))
    })?;
    report.device = Some(Gpu::from(&physical));
    let device = gpu::RayTracingDevice::new(&physical)?;
    let (structures, sizes) = gpu::Structures::build(&device, &scene)?;
    report.acceleration_structures = Some(report::Structures::from(&sizes));
    let mut tracer = gpu::Tracer::new(&device, structures, &scene)?;

    let ray_query = tracer.trace_ray_query()?;
    report.ray_query = Some(compare_with(&reference, &ray_query)?);
    output::write_image(&output.join("ray-query.png"), &ray_query)?;
    let pipeline = tracer.trace_pipeline()?;
    report.pipeline = Some(compare_with(&reference, &pipeline)?);
    output::write_image(&output.join("pipeline.png"), &pipeline)?;

    let hits = Hits {
        width: reference.width(),
        height: reference.height(),
        reference: HitMap::from(&reference),
        ray_query: HitMap::from(&ray_query),
        pipeline: HitMap::from(&pipeline),
    };
    output::write_hits(&output.join("hits.json"), &hits)
}

fn compare_with(
    reference: &Image<Sample>,
    traced: &Image<Traced>,
) -> Result<compare::Comparison, Failed> {
    compare(reference, traced).map_err(|error| Failed::found(Step::Compare, &error))
}
