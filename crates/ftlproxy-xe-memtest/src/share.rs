// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::process::{Command, Stdio};

use clap::ValueEnum;
use ftlproxy_host_driver::prime;
use ftlproxy_uapi::drm::{DRM_IOCTL_PRIME_FD_TO_HANDLE, DRM_IOCTL_PRIME_HANDLE_TO_FD, DrmGemClose};
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::PAGE_SIZE as PAGE;

use crate::error::{MemtestError, SharedMapping};
use crate::handle::Handle;
use crate::kernel_log::KernelLog;
use crate::mapping::Mapping;
use crate::object::{Object, create_gem, length, pattern, write_pattern};
use crate::report::{Failed, Got, Step, StepKind, failed};
use crate::{ADDRESS, Cli, bind, create_vm, open_node, pat, unbind, vram};

const EXPORTER: usize = 0;
const IMPORTER: usize = 1;
const BUFFER: usize = 2;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Scenario {
    /// An object in VRAM that a second process imports from its standard input, binds, reads
    /// through a mapping and writes to, which the exporting process then reads.
    CrossProcess,
    /// The importing process of `cross-process`, which imports the dma-buf on its standard input.
    Import,
    /// An object in VRAM that a second file imports once the exporting file closed, binds, and
    /// reads and writes through a mapping of the object and one of the dma-buf.
    ExporterClosed,
    /// As `exporter-closed`, with an object in system memory.
    ExporterClosedSystem,
    /// An object in VRAM whose exporting file closes while a second file has it mapped, which the
    /// second file then reads and writes through that mapping and binds.
    ExporterClosedWhileMapped,
    /// An object in VRAM that its file maps as a dma-buf before any fake offset, and reads through
    /// that mapping after a mapping of a second object, which takes its place in the shared memory
    /// region of a device with 64 KiB of VRAM. A second file imports it, and once the exporting
    /// file closed, the run writes and reads it through the mapping of the dma-buf, and reads it
    /// through a mapping of the second file.
    BufferMappedFirst,
    /// An object private to a VM, whose export fails with `EPERM`.
    VmPrivate,
    /// An object in VRAM that a second file imports and exports again once the exporting file
    /// closed, which a third file imports, binds and reads.
    Reexported,
}

#[derive(Clone, Copy)]
enum Placement {
    System,
    Vram,
}

pub(crate) fn run(cli: &Cli, scenario: Scenario, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let kernel_log = KernelLog::open().map_err(failed(StepKind::KernelLog))?;
    match scenario {
        Scenario::CrossProcess => cross_process(cli, steps),
        Scenario::Import => import_from_stdin(cli, steps),
        Scenario::ExporterClosed => exporter_closed(cli, Placement::Vram, steps),
        Scenario::ExporterClosedSystem => exporter_closed(cli, Placement::System, steps),
        Scenario::ExporterClosedWhileMapped => exporter_closed_while_mapped(cli, steps),
        Scenario::BufferMappedFirst => buffer_mapped_first(cli, steps),
        Scenario::VmPrivate => vm_private(cli, steps),
        Scenario::Reexported => reexported(cli, steps),
    }?;
    let warnings = kernel_log.warnings().map_err(failed(StepKind::KernelLog))?;
    if !warnings.is_empty() {
        let logged = MemtestError::KernelWarned { warnings };
        return Err(failed(StepKind::KernelLog)(logged));
    }
    steps.push(Step::new(StepKind::KernelLog, Got::Nothing));
    Ok(())
}

fn cross_process(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let file = open_node(&cli.node, steps)?;
    let object = create(cli, &file, Placement::Vram, steps)?;
    let buffer = export(&file, &object.gem, steps)?;
    run_importer(cli, buffer, steps)?;
    read_back(&object.mapping, 0, IMPORTER, SharedMapping::Exporter, steps)?;
    object.close(steps)
}

fn run_importer(cli: &Cli, buffer: File, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let importer_failed = failed(StepKind::Importer);
    let program = env::current_exe()
        .map_err(|error| importer_failed(MemtestError::ImporterUnstarted(error)))?;
    let report = io::stderr().as_fd().try_clone_to_owned();
    let report = report.map_err(|error| importer_failed(MemtestError::ImporterUnstarted(error)))?;
    let pat_index = cli.pat_index.map(|index| format!("--pat-index={index}"));
    let import = Scenario::Import.to_possible_value();
    let import = import.expect("every scenario is a value of --share");
    let status = Command::new(program)
        .args(["--share", import.get_name()])
        .args(pat_index)
        .arg(&cli.node)
        .stdin(Stdio::from(buffer))
        .stdout(Stdio::from(report))
        .status()
        .map_err(|error| importer_failed(MemtestError::ImporterUnstarted(error)))?;
    if !status.success() {
        return Err(importer_failed(MemtestError::ImporterFailed(status)));
    }
    steps.push(Step::new(StepKind::Importer, Got::Nothing));
    Ok(())
}

fn import_from_stdin(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let buffer = io::stdin().as_fd().try_clone_to_owned();
    let buffer = File::from(
        buffer.map_err(|error| failed(StepKind::Import)(MemtestError::BufferUnread(error)))?,
    );
    let file = open_node(&cli.node, steps)?;
    let object = import(&file, &buffer, steps)?;
    bound(cli, &file, &object, steps, |steps| {
        read_back(
            &object.mapping,
            PAGE,
            EXPORTER,
            SharedMapping::Import,
            steps,
        )?;
        write_importer_pattern(&object.mapping, steps);
        Ok(())
    })?;
    object.close(steps)
}

fn exporter_closed(cli: &Cli, placement: Placement, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let buffer = {
        let file = open_node(&cli.node, steps)?;
        let object = create(cli, &file, placement, steps)?;
        let buffer = export(&file, &object.gem, steps)?;
        object.close(steps)?;
        close_file(file, steps);
        buffer
    };
    let file = open_node(&cli.node, steps)?;
    let object = import(&file, &buffer, steps)?;
    bound(cli, &file, &object, steps, |steps| {
        read_back(
            &object.mapping,
            PAGE,
            EXPORTER,
            SharedMapping::Import,
            steps,
        )?;
        write_importer_pattern(&object.mapping, steps);
        Ok(())
    })?;
    let mapped = map_buffer(&buffer, object.size, steps)?;
    read_back(&mapped, PAGE, EXPORTER, SharedMapping::Buffer, steps)?;
    read_back(&mapped, 0, IMPORTER, SharedMapping::Buffer, steps)?;
    write_page(&mapped, PAGE, BUFFER, steps);
    read_back(&object.mapping, PAGE, BUFFER, SharedMapping::Import, steps)?;
    unmap(mapped, steps)?;
    object.close(steps)
}

fn exporter_closed_while_mapped(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let exporting = open_node(&cli.node, steps)?;
    let exported = create(cli, &exporting, Placement::Vram, steps)?;
    let buffer = export(&exporting, &exported.gem, steps)?;
    let file = open_node(&cli.node, steps)?;
    let object = import(&file, &buffer, steps)?;
    read_back(
        &object.mapping,
        PAGE,
        EXPORTER,
        SharedMapping::Import,
        steps,
    )?;
    exported.close(steps)?;
    close_file(exporting, steps);
    write_importer_pattern(&object.mapping, steps);
    read_back(
        &object.mapping,
        PAGE,
        EXPORTER,
        SharedMapping::Import,
        steps,
    )?;
    bound(cli, &file, &object, steps, |steps| {
        read_back(&object.mapping, 0, IMPORTER, SharedMapping::Import, steps)
    })?;
    object.close(steps)
}

fn buffer_mapped_first(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let file = open_node(&cli.node, steps)?;
    let (buffer, mapped, (imported, size)) = {
        let exporting = open_node(&cli.node, steps)?;
        let vram = vram(&exporting).map_err(failed(StepKind::GemCreate))?;
        let (gem, size) = create_gem(&exporting, Some(vram), 0, steps)?;
        let buffer = export(&exporting, &gem, steps)?;
        let mapped = map_buffer(&buffer, size, steps)?;
        write_pattern(&mapped, EXPORTER, steps)?;
        let other = Object::create(cli, Some(vram), &exporting, BUFFER, steps)?;
        read_back(&mapped, PAGE, EXPORTER, SharedMapping::Buffer, steps)?;
        other.close(steps)?;
        let imported = import_handle(&file, &buffer, steps)?;
        gem.destroy(steps)?;
        close_file(exporting, steps);
        (buffer, mapped, imported)
    };
    write_importer_pattern(&mapped, steps);
    read_back(&mapped, PAGE, EXPORTER, SharedMapping::Buffer, steps)?;
    let object = Object::map(&file, imported, size, steps)?;
    read_back(&object.mapping, 0, IMPORTER, SharedMapping::Import, steps)?;
    read_back(
        &object.mapping,
        PAGE,
        EXPORTER,
        SharedMapping::Import,
        steps,
    )?;
    unmap(mapped, steps)?;
    drop(buffer);
    object.close(steps)
}

fn vm_private(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let file = open_node(&cli.node, steps)?;
    let vm = create_vm(&file, steps)?;
    let (gem, _) = create_gem(&file, None, vm.id(), steps)?;
    match prime::handle_to_fd(file.as_fd(), gem.id()) {
        Err(Errno::EPERM) => steps.push(Step::new(StepKind::ExportRefused, Got::Nothing)),
        Err(errno) => {
            let cmd = DRM_IOCTL_PRIME_HANDLE_TO_FD;
            return Err(failed(StepKind::ExportRefused)(MemtestError::Ioctl {
                cmd,
                errno,
            }));
        }
        Ok(_exported) => {
            return Err(failed(StepKind::ExportRefused)(
                MemtestError::PrivateExportAccepted,
            ));
        }
    }
    gem.destroy(steps)?;
    vm.destroy(steps)
}

fn reexported(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let exporting = open_node(&cli.node, steps)?;
    let exported = create(cli, &exporting, Placement::Vram, steps)?;
    let buffer = export(&exporting, &exported.gem, steps)?;
    let importing = open_node(&cli.node, steps)?;
    let imported = import(&importing, &buffer, steps)?;
    exported.close(steps)?;
    close_file(exporting, steps);
    drop(buffer);
    let buffer = export(&importing, &imported.gem, steps)?;
    let file = open_node(&cli.node, steps)?;
    let object = import(&file, &buffer, steps)?;
    bound(cli, &file, &object, steps, |steps| {
        read_back(
            &object.mapping,
            PAGE,
            EXPORTER,
            SharedMapping::Import,
            steps,
        )
    })?;
    object.close(steps)?;
    imported.close(steps)
}

fn create<'file>(
    cli: &Cli,
    file: &'file File,
    placement: Placement,
    steps: &mut Vec<Step>,
) -> Result<Object<'file>, Failed> {
    let vram = match placement {
        Placement::System => None,
        Placement::Vram => Some(vram(file).map_err(failed(StepKind::GemCreate))?),
    };
    Object::create(cli, vram, file, EXPORTER, steps)
}

fn export(
    file: &File,
    gem: &Handle<'_, DrmGemClose>,
    steps: &mut Vec<Step>,
) -> Result<File, Failed> {
    let buffer = prime::handle_to_fd(file.as_fd(), gem.id()).map_err(|errno| {
        let cmd = DRM_IOCTL_PRIME_HANDLE_TO_FD;
        failed(StepKind::Export)(MemtestError::Ioctl { cmd, errno })
    })?;
    steps.push(Step::new(StepKind::Export, Got::Nothing));
    Ok(File::from(buffer))
}

fn import<'file>(
    file: &'file File,
    buffer: &File,
    steps: &mut Vec<Step>,
) -> Result<Object<'file>, Failed> {
    let (gem, size) = import_handle(file, buffer, steps)?;
    Object::map(file, gem, size, steps)
}

fn import_handle<'file>(
    file: &'file File,
    buffer: &File,
    steps: &mut Vec<Step>,
) -> Result<(Handle<'file, DrmGemClose>, u64), Failed> {
    let handle = prime::fd_to_handle(file.as_fd(), buffer.as_fd()).map_err(|errno| {
        let cmd = DRM_IOCTL_PRIME_FD_TO_HANDLE;
        failed(StepKind::Import)(MemtestError::Ioctl { cmd, errno })
    })?;
    let gem = Handle::new(file, handle);
    let size = buffer_size(buffer).map_err(failed(StepKind::Import))?;
    steps.push(Step::new(StepKind::Import, Got::Object { handle, size }));
    Ok((gem, size))
}

fn buffer_size(mut buffer: &File) -> Result<u64, MemtestError> {
    buffer
        .seek(SeekFrom::End(0))
        .map_err(MemtestError::BufferUnread)
}

fn map_buffer(buffer: &File, size: u64, steps: &mut Vec<Step>) -> Result<Mapping, Failed> {
    let mapped = Mapping::new(buffer, 0, length(size), libc::MAP_SHARED);
    let mapped = mapped.map_err(failed(StepKind::MapBuffer))?;
    steps.push(Step::new(StepKind::MapBuffer, Got::Nothing));
    Ok(mapped)
}

fn unmap(mapping: Mapping, steps: &mut Vec<Step>) -> Result<(), Failed> {
    mapping.unmap().map_err(failed(StepKind::Unmap))?;
    steps.push(Step::new(StepKind::Unmap, Got::Nothing));
    Ok(())
}

fn close_file(file: File, steps: &mut Vec<Step>) {
    drop(file);
    steps.push(Step::new(StepKind::FileClose, Got::Nothing));
}

fn bound<T>(
    cli: &Cli,
    file: &File,
    object: &Object<'_>,
    steps: &mut Vec<Step>,
    while_bound: impl FnOnce(&mut Vec<Step>) -> Result<T, Failed>,
) -> Result<T, Failed> {
    let vm = create_vm(file, steps)?;
    let pat_index = pat::pat_index(file, cli.pat_index).map_err(failed(StepKind::Bind))?;
    bind(file, vm.id(), pat_index, object, ADDRESS, steps)?;
    let result = while_bound(steps)?;
    unbind(file, vm.id(), ADDRESS, object.size, steps)?;
    vm.destroy(steps)?;
    Ok(result)
}

fn write_importer_pattern(mapping: &Mapping, steps: &mut Vec<Step>) {
    write_page(mapping, 0, IMPORTER, steps);
}

fn write_page(mapping: &Mapping, offset: usize, index: usize, steps: &mut Vec<Step>) {
    mapping.write(offset, &pattern(index));
    steps.push(Step::new(
        StepKind::WritePattern,
        Got::Bytes { offset, len: PAGE },
    ));
}

fn read_back(
    mapping: &Mapping,
    offset: usize,
    index: usize,
    through: SharedMapping,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    if mapping.read(offset, PAGE) != pattern(index) {
        let missing = MemtestError::SharedPatternMissing { through, offset };
        return Err(failed(StepKind::ReadBack)(missing));
    }
    steps.push(Step::new(
        StepKind::ReadBack,
        Got::Bytes { offset, len: PAGE },
    ));
    Ok(())
}
