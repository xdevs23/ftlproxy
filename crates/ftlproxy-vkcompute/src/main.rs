// SPDX-License-Identifier: GPL-3.0-only

mod gpu;
mod report;

use std::process::ExitCode;

use ash::vk;
use ftlproxy_compute::{ELEMENTS, SEED, check, fill};
use ftlproxy_report::exit;
use ftlproxy_vulkan::{Device, Gpu, InstanceRequest, load_instance};
use report::{Buffer, Failed, Memory, Report, Step};
use zerocopy::IntoBytes;

fn main() -> ExitCode {
    let mut report = Report::default();
    report.failed = run(&mut report).err();
    exit(&report)
}

fn run(report: &mut Report) -> Result<(), Failed> {
    let instance = load_instance(c"ftlproxy-vkcompute", InstanceRequest::default())?;
    let physical =
        instance.select_physical_device(vk::QueueFlags::COMPUTE, |_, _| Ok::<_, Failed>(true))?;
    report.device = Some(Gpu::from(&physical));

    let device = Device::new(&physical)?;
    let types = gpu::host_coherent_types(
        device.memory_properties(),
        gpu::buffer_memory_types(&device)?,
    );
    if types.is_empty() {
        return Err(Failed::found(
            Step::Memory,
            &"no memory type for the buffer is host coherent",
        ));
    }
    let pipeline = gpu::ComputePipeline::new(&device)?;
    let mut values = vec![0; ELEMENTS];
    for (type_index, memory) in types {
        report.buffers.push(Buffer {
            memory: Memory::of(type_index, memory),
            checked: None,
        });
        fill(&mut values);
        let buffer = gpu::create_buffer(&device, type_index, &values)?;
        pipeline.dispatch(&buffer, SEED)?;
        values.as_mut_bytes().copy_from_slice(buffer.bytes());
        let checked = check(&values);
        if let Some(entry) = report.buffers.last_mut() {
            entry.checked = Some(checked);
        }
    }
    Ok(())
}
