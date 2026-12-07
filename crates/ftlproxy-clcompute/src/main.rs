// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::ExitCode;
use std::ptr;

use ftlproxy_compute::pci::{self, PciAddress};
use ftlproxy_compute::report;
use ftlproxy_compute::{Checked, ELEMENTS, KERNEL_ENTRY, OPENCL_KERNEL, SEED, check, fill};
use ftlproxy_report::{NextStep, exit};
use opencl3::command_queue::CommandQueue;
use opencl3::context::Context;
use opencl3::device::{
    CL_DEVICE_PCI_BUS_INFO_KHR, CL_DEVICE_TYPE_GPU, get_all_devices, get_device_info,
    get_device_pci_bus_info_khr,
};
use opencl3::error_codes::ClError;
use opencl3::kernel::{ExecuteKernel, Kernel, create_kernel};
use opencl3::memory::{Buffer, CL_MEM_READ_WRITE};
use opencl3::types::{CL_BLOCKING, cl_uint};
use serde::Serialize;

type Report = report::Report<Gpu, Step, i32, Checked<u32, u32>>;

type Failed = ftlproxy_report::Failed<Step, i32>;

const PCI_DEVICES: &str = "/sys/bus/pci/devices";

#[derive(Serialize)]
struct Gpu {
    name: String,
    pci_address: PciAddress,
    vendor_id: u16,
    device_id: u16,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Device,
    PciFunction,
    Context,
    Queue,
    Program,
    Kernel,
    Buffer,
    Write,
    Dispatch,
    Finish,
    Read,
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Device => "check with clinfo that an OpenCL platform lists the GPU",
            Step::PciFunction => {
                "check with clinfo that the GPU shows its PCI bus info, and that sysfs lists the \
                 PCI function at that address"
            }
            Step::Context | Step::Queue => {
                "check the kernel log for an error of the GPU driver when the device was opened"
            }
            Step::Program => "read the build log of the kernel in the error",
            Step::Kernel => "check that the OpenCL C source defines the kernel that the tool names",
            Step::Buffer => "check with clinfo how much memory the GPU offers for one buffer",
            Step::Write | Step::Read => {
                "check the kernel log and the relay log for a copy between the CPU and the GPU \
                 that failed"
            }
            Step::Dispatch => "check the kernel log and the relay log for an EXEC call that failed",
            Step::Finish => "check the kernel log for a hang or a reset of the GPU",
        }
    }
}

fn opencl(step: Step) -> impl FnOnce(ClError) -> Failed {
    move |error| Failed::call(step, error.0, &error)
}

fn main() -> ExitCode {
    let mut report = Report::default();
    let failed = run(&mut report).err();
    report.failed.extend(failed);
    exit(&report)
}

fn run(report: &mut Report) -> Result<(), Failed> {
    let device = *get_all_devices(CL_DEVICE_TYPE_GPU)
        .map_err(opencl(Step::Device))?
        .first()
        .ok_or_else(|| Failed::found(Step::Device, &"no OpenCL platform has a GPU"))?;
    let device = opencl3::device::Device::new(device);
    let name = device.name().map_err(opencl(Step::Device))?;
    let bus = get_device_info(device.id(), CL_DEVICE_PCI_BUS_INFO_KHR)
        .map_err(|code| Failed::call(Step::PciFunction, code, &ClError(code)))?;
    let bus = get_device_pci_bus_info_khr(&Vec::from(bus));
    let pci_address = PciAddress {
        domain: bus.pci_domain,
        bus: bus.pci_bus,
        device: bus.pci_device,
        function: bus.pci_function,
    };
    let function = Path::new(PCI_DEVICES).join(pci_address.to_string());
    let read_id = |file| {
        let path = function.join(file);
        pci::read_id(&path).map_err(|error| {
            Failed::found(Step::PciFunction, &format!("{}: {error}", path.display()))
        })
    };
    report.device = Some(Gpu {
        name,
        pci_address,
        vendor_id: read_id("vendor")?,
        device_id: read_id("device")?,
    });

    let context = Context::from_device(&device).map_err(opencl(Step::Context))?;
    let queue = CommandQueue::create_default_with_properties(&context, 0, 0)
        .map_err(opencl(Step::Queue))?;
    let program =
        opencl3::program::Program::create_and_build_from_source(&context, OPENCL_KERNEL, "")
            .map_err(|error| Failed::found(Step::Program, &error))?;
    let kernel = create_kernel(program.get(), KERNEL_ENTRY)
        .map(Kernel::new)
        .map_err(|code| Failed::call(Step::Kernel, code, &ClError(code)))?;
    // SAFETY: the buffer has no host pointer.
    let mut buffer = unsafe {
        Buffer::<cl_uint>::create(&context, CL_MEM_READ_WRITE, ELEMENTS, ptr::null_mut())
    }
    .map_err(opencl(Step::Buffer))?;

    let mut values = vec![0; ELEMENTS];
    fill(&mut values);
    // SAFETY: the write blocks until the runtime read `values`, which fits the buffer.
    let _completed_by_the_blocking_write =
        unsafe { queue.enqueue_write_buffer(&mut buffer, CL_BLOCKING, 0, &values, &[]) }
            .map_err(opencl(Step::Write))?;
    let mut dispatch = ExecuteKernel::new(&kernel);
    // SAFETY: the kernel declares its first argument as the buffer.
    let with_buffer = unsafe { dispatch.set_arg(&buffer) };
    // SAFETY: the kernel declares its second argument as a `uint`, the type of `SEED`.
    let with_seed = unsafe { with_buffer.set_arg(&SEED) };
    let sized = with_seed.set_global_work_size(ELEMENTS);
    // SAFETY: both arguments of the kernel are set, and the work items cover the buffer.
    let _completed_before_the_finish =
        unsafe { sized.enqueue_nd_range(&queue) }.map_err(opencl(Step::Dispatch))?;
    queue.finish().map_err(opencl(Step::Finish))?;
    // SAFETY: the read blocks until the runtime wrote `values`, which the buffer fits.
    let _completed_by_the_blocking_read =
        unsafe { queue.enqueue_read_buffer(&buffer, CL_BLOCKING, 0, &mut values, &[]) }
            .map_err(opencl(Step::Read))?;
    report.checked = Some(check(&values));
    Ok(())
}
