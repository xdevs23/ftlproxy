// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{self, File, OpenOptions};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use ftlproxy_host_driver::{call, device_file, pick_vendor};
use ftlproxy_report::exit;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE,
    DRM_XE_DEVICE_QUERY_MEM_REGIONS, DRM_XE_MEM_REGION_CLASS_VRAM, DRM_XE_VM_BIND_OP_MAP,
    DRM_XE_VM_BIND_OP_MAP_USERPTR, DRM_XE_VM_BIND_OP_UNMAP, DrmXeVmBind, DrmXeVmBindOp,
    DrmXeVmCreate, DrmXeVmDestroy,
};
use ftlproxy_wire::pages::PAGE_SIZE as PAGE;
use ftlproxy_xe::{DRIVER_NAME, Xe};
use ftlproxy_xe_host::query;

use error::MemtestError;
use exec::exec_twice;
use handle::Handle;
use mapping::Mapping;
use object::{Object, pattern, write_pattern};
use report::{Failed, Got, Report, Step, StepKind, failed};
use share::Scenario;

mod error;
mod exec;
mod handle;
mod kernel_log;
mod mapping;
mod object;
mod pat;
mod report;
mod share;

const ADDRESS: u64 = 0x1a_0000;
const SECOND_ADDRESS: u64 = 0x2a_0000;

#[derive(Parser)]
#[command(about)]
struct Cli {
    /// The render node.
    node: PathBuf,
    /// The PAT index of the binds, instead of the one of cached memory that is coherent between the
    /// GPU and the CPU, which the quirk table of xe has for the device.
    #[arg(long)]
    pat_index: Option<u16>,
    /// The objects of the run.
    #[arg(long, value_enum, default_value_t = Objects::System)]
    objects: Objects,
    /// Unbinds the transport device at this PCI address from its driver and binds it again at the
    /// end, with the file still open.
    #[arg(long)]
    rebind: Option<String>,
    /// Maps each object privately and writable before its shared mapping, and fails unless the
    /// mapping fails with `EINVAL`.
    #[arg(long)]
    map_private: bool,
    /// Shares objects between DRM files as dma-bufs, in place of the objects of `--objects`.
    #[arg(long, value_enum, conflicts_with_all = ["objects", "rebind", "map_private"])]
    share: Option<Scenario>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Objects {
    /// One object in system memory, which the run binds.
    System,
    /// One object in VRAM, which the run binds.
    Vram,
    /// Three objects in VRAM, more than the shared memory region of a device with 64 KiB of VRAM
    /// maps at a time, of which the run reads the first one back after the others, without a
    /// bind.
    VramRelease,
    /// One object in VRAM, which the run leaves open and mapped until the program exits, so that
    /// the shared memory region still maps it at the reset of `--rebind`.
    VramOpen,
    /// An object in system memory and one in VRAM, which the run binds, the one in VRAM after it
    /// read both back.
    Both,
    /// An object in system memory, one in VRAM and one with a batch, which the run binds and
    /// submits twice, and whose stored dwords it reads back after each wait.
    Exec,
    /// Two pages of memory of the program, which the run binds with `MAP_USERPTR`.
    Userptr,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut steps = Vec::new();
    let failed = run(&cli, &mut steps).err();
    exit(&Report { steps, failed })
}

fn run(cli: &Cli, steps: &mut Vec<Step>) -> Result<(), Failed> {
    if let Some(scenario) = cli.share {
        return share::run(cli, scenario, steps);
    }
    let file = open_node(&cli.node, steps)?;
    let vm_handle = create_vm(&file, steps)?;
    let vm = vm_handle.id();

    let vram = || vram(&file).map_err(failed(StepKind::GemCreate));
    let pat_index = || pat::pat_index(&file, cli.pat_index).map_err(failed(StepKind::Bind));
    let mut _vram_open_until_return = None;
    match cli.objects {
        Objects::System => bind_one(cli, &file, vm, pat_index()?, None, steps)?,
        Objects::Vram => bind_one(cli, &file, vm, pat_index()?, Some(vram()?), steps)?,
        Objects::VramRelease => read_back_after_others(cli, vram()?, &file, steps)?,
        Objects::VramOpen => {
            _vram_open_until_return = Some(Object::create(cli, Some(vram()?), &file, 0, steps)?);
        }
        Objects::Both => bind_both(cli, &file, vm, pat_index()?, vram()?, steps)?,
        Objects::Exec => exec_twice(cli, &file, vm, pat_index()?, vram()?, steps)?,
        Objects::Userptr => bind_memory(&file, vm, pat_index()?, steps)?,
    }

    vm_handle.destroy(steps)?;
    match &cli.rebind {
        Some(transport) => rebind(transport, steps),
        None => Ok(()),
    }
}

fn open_node(node: &Path, steps: &mut Vec<Step>) -> Result<File, Failed> {
    let file = open(node).map_err(failed(StepKind::Open))?;
    steps.push(Step::new(StepKind::Open, Got::Nothing));
    Ok(file)
}

fn create_vm<'file>(
    file: &'file File,
    steps: &mut Vec<Step>,
) -> Result<Handle<'file, DrmXeVmDestroy>, Failed> {
    let mut vm_create = DrmXeVmCreate::default();
    ioctl(file, DRM_IOCTL_XE_VM_CREATE, &mut vm_create).map_err(failed(StepKind::VmCreate))?;
    let vm = vm_create.vm_id;
    steps.push(Step::new(StepKind::VmCreate, Got::Vm { vm }));
    Ok(Handle::new(file, vm))
}

fn bind_one(
    cli: &Cli,
    file: &File,
    vm: u32,
    pat_index: u16,
    vram: Option<u32>,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let object = Object::create(cli, vram, file, 0, steps)?;
    bind(file, vm, pat_index, &object, ADDRESS, steps)?;
    unbind(file, vm, ADDRESS, object.size, steps)?;
    object.close(steps)
}

fn bind_memory(file: &File, vm: u32, pat_index: u16, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let mapping = Mapping::anonymous(2 * PAGE).map_err(failed(StepKind::Map))?;
    steps.push(Step::new(StepKind::Map, Got::Nothing));
    write_pattern(&mapping, 0, steps)?;
    let range = u64::try_from(mapping.len).expect("a mapping fits in 64 bits");
    let addr = ADDRESS;
    let mut map = DrmXeVmBindOp {
        op: DRM_XE_VM_BIND_OP_MAP_USERPTR,
        addr,
        range,
        pat_index,
        ..Default::default()
    };
    let memory = u64::try_from(mapping.addr.addr()).expect("an address fits in 64 bits");
    map.anon_1.bindgen_union_field = [memory];
    bind_op(file, vm, map).map_err(failed(StepKind::Bind))?;
    steps.push(Step::new(StepKind::Bind, Got::Binding { addr, range }));
    unbind(file, vm, addr, range, steps)?;
    mapping.unmap().map_err(failed(StepKind::Unmap))?;
    steps.push(Step::new(StepKind::Unmap, Got::Nothing));
    Ok(())
}

fn read_back_after_others(
    cli: &Cli,
    vram: u32,
    file: &File,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let objects = (0..3)
        .map(|index| Object::create(cli, Some(vram), file, index, steps))
        .collect::<Result<Vec<_>, _>>()?;
    if objects[0].mapping.read(PAGE, PAGE) != pattern(0) {
        return Err(failed(StepKind::ReadBack)(MemtestError::FirstPatternLost));
    }
    let read = Got::Bytes {
        offset: PAGE,
        len: PAGE,
    };
    steps.push(Step::new(StepKind::ReadBack, read));
    for object in objects {
        object.close(steps)?;
    }
    Ok(())
}

fn bind_both(
    cli: &Cli,
    file: &File,
    vm: u32,
    pat_index: u16,
    vram: u32,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let objects = [
        Object::create(cli, None, file, 0, steps)?,
        Object::create(cli, Some(vram), file, 1, steps)?,
    ];
    let addresses = [ADDRESS, SECOND_ADDRESS];
    bind(file, vm, pat_index, &objects[0], addresses[0], steps)?;
    for (index, object) in objects.iter().enumerate() {
        if object.mapping.read(PAGE, PAGE) != pattern(index) {
            let lost = MemtestError::PatternLostAfterBind { object: index };
            return Err(failed(StepKind::ReadBack)(lost));
        }
    }
    let read = Got::Bytes {
        offset: PAGE,
        len: PAGE,
    };
    steps.push(Step::new(StepKind::ReadBack, read));
    bind(file, vm, pat_index, &objects[1], addresses[1], steps)?;
    for (object, address) in objects.iter().zip(addresses) {
        unbind(file, vm, address, object.size, steps)?;
    }
    for object in objects {
        object.close(steps)?;
    }
    Ok(())
}

fn bind(
    file: &File,
    vm: u32,
    pat_index: u16,
    object: &Object,
    addr: u64,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let range = object.size;
    let map = DrmXeVmBindOp {
        op: DRM_XE_VM_BIND_OP_MAP,
        obj: object.gem.id(),
        addr,
        range,
        pat_index,
        ..Default::default()
    };
    bind_op(file, vm, map).map_err(failed(StepKind::Bind))?;
    steps.push(Step::new(StepKind::Bind, Got::Binding { addr, range }));
    Ok(())
}

fn unbind(
    file: &File,
    vm: u32,
    addr: u64,
    range: u64,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let unmap = DrmXeVmBindOp {
        op: DRM_XE_VM_BIND_OP_UNMAP,
        addr,
        range,
        ..Default::default()
    };
    bind_op(file, vm, unmap).map_err(failed(StepKind::Unbind))?;
    steps.push(Step::new(StepKind::Unbind, Got::Nothing));
    Ok(())
}

fn rebind(transport: &str, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let device = virtio_device(transport).map_err(failed(StepKind::Rebind))?;
    for action in ["unbind", "bind"] {
        let path = Path::new(VIRTIO_DRIVER).join(action);
        fs::write(path, &device).map_err(|error| {
            failed(StepKind::Rebind)(MemtestError::VirtioDriverUnwritten(error))
        })?;
    }
    steps.push(Step::new(StepKind::Rebind, Got::Nothing));
    Ok(())
}

const VIRTIO_DRIVER: &str = "/sys/bus/virtio/drivers/ftlproxy";

fn virtio_device(address: &str) -> Result<String, MemtestError> {
    let entries = fs::read_dir(Path::new("/sys/bus/pci/devices").join(address))
        .map_err(MemtestError::PciFunctionUnread)?;
    let mut devices = Vec::new();
    for entry in entries {
        let name = entry
            .map_err(MemtestError::PciFunctionUnread)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with("virtio") {
            devices.push(name);
        }
    }
    devices.sort();
    match devices.len() {
        0 => Err(MemtestError::NoVirtioDevice),
        1 => Ok(devices.remove(0)),
        _ => Err(MemtestError::SeveralVirtioDevices { devices }),
    }
}

fn vram(file: &File) -> Result<u32, MemtestError> {
    let data = query(file, DRM_XE_DEVICE_QUERY_MEM_REGIONS)?;
    let vram = DRM_XE_MEM_REGION_CLASS_VRAM;
    let region = query::mem_regions(&data)
        .map_err(|_| MemtestError::MemRegionsMalformed)?
        .find(|region| u32::from(region.mem_class) == vram)
        .ok_or(MemtestError::NoVram)?;
    let instance = region.instance;
    1u32.checked_shl(instance.into())
        .ok_or(MemtestError::VramInstanceBeyondPlacements { instance })
}

fn query(file: &File, query: u32) -> Result<Vec<u8>, MemtestError> {
    query::device_query(&file.as_fd(), query).map_err(|errno| MemtestError::Ioctl {
        cmd: DRM_IOCTL_XE_DEVICE_QUERY,
        errno,
    })
}

fn open(node: &Path) -> Result<File, MemtestError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(MemtestError::NodeUnopened)?;
    let version = device_file::drm_version(file.as_fd()).map_err(MemtestError::VersionUnread)?;
    let xe = |name: &[u8]| (name == DRIVER_NAME.as_bytes()).then_some(Xe);
    let Xe = pick_vendor(&version.name, xe).map_err(MemtestError::OtherDriver)?;
    Ok(file)
}

fn bind_op(file: &File, vm: u32, op: DrmXeVmBindOp) -> Result<(), MemtestError> {
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        ..Default::default()
    };
    let one: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
    *one = op;
    ioctl(file, DRM_IOCTL_XE_VM_BIND, &mut bind)
}

fn ioctl<T>(file: &File, cmd: u32, argument: &mut T) -> Result<(), MemtestError> {
    // SAFETY: the argument is the struct of the command, whose size `call` checks. Every pointer
    // of an argument here points to as many bytes as the argument gives, which outlive the call:
    // the engine of EXEC_QUEUE_CREATE, the sync entry of EXEC and the handle of SYNCOBJ_WAIT. The
    // address of WAIT_USER_FENCE is in the mapping of an object that outlives the call, and the
    // memory of a MAP_USERPTR bind is a mapping that the run unmaps only after the unbind.
    unsafe { call(&file.as_fd(), cmd, argument) }
        .map_err(|errno| MemtestError::Ioctl { cmd, errno })
}
