// SPDX-License-Identifier: GPL-3.0-only

mod report;
mod ze;

use std::process::ExitCode;

use ftlproxy_compute::{ELEMENTS, KERNEL_ENTRY, SEED, check, fill};
use ftlproxy_report::exit;
use report::{Failed, Report};
use ze::{Argument, Ze, ZeError};

static KERNEL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/complement.cl.spv"));

fn main() -> ExitCode {
    let mut report = Report::default();
    let failed = run(&mut report).err().map(Failed::from);
    report.failed.extend(failed);
    exit(&report)
}

fn run(report: &mut Report) -> Result<(), ZeError> {
    let gpu = Ze::load()?.first_gpu()?;
    report.device = Some(gpu.info()?.into());
    let context = gpu.context()?;
    let mut list = context.command_list()?;
    let kernel = context.module(KERNEL)?.kernel(KERNEL_ENTRY)?;
    let mut host = context.host_buffer::<u32>(ELEMENTS)?;
    let device = context.device_buffer::<u32>(ELEMENTS)?;
    let items = u32::try_from(ELEMENTS).expect("the elements fit a u32");

    fill(host.values_mut()?);
    let mut submission = list.submission();
    submission.copy(&device, &host)?;
    submission.launch(
        &kernel,
        items,
        &[Argument::Buffer(&device), Argument::value(&SEED)],
    )?;
    submission.copy(&host, &device)?;
    submission.wait()?;
    report.checked = Some(check(host.values_mut()?));
    Ok(())
}
