// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::iter;
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Command, ExitCode, ExitStatus};

use clap::builder::NonEmptyStringValueParser;
use clap::{Args, Parser};
use ftlproxy_host_driver::device_file::drm_version;
use ftlproxy_host_driver::{HostDriver, pick_vendor};
use ftlproxy_qemu::{SocketPath, SocketPathError, TransportDevice};
use ftlproxy_render_nodes::KernelDevices;
use ftlproxy_report::print_failure;
use ftlproxy_vendors_host::Vendor;
use launch_error::{LaunchError, SocketJournal};
use nix::sys::signal::{SigSet, Signal};
use relay::{DisplayArgs, RelayProgram};
use render_node::RenderNode;
use transient_units::{
    BUSCTL, HostChanges, JOURNALCTL, PKCHECK, SYSTEMD_RUN, ScopePermission, ServedVm,
    manage_units_check_arguments, socket_journal_arguments,
};
use vm_name::VmName;

mod launch_error;
mod relay;
mod render_node;
#[cfg(test)]
mod tests;
mod transient_units;
mod vm_name;

#[derive(Parser)]
#[command(about)]
enum Cli {
    /// Serves the VM until the launcher ends, as Ctrl-C ends it, and prints the -readconfig file of
    /// the VM once its socket listens.
    Serve(Serve),
    /// Prints the file that the VM's QEMU reads with -readconfig to attach the transport device on
    /// the socket of the VM, without serving the VM.
    Config {
        /// The name of the VM.
        #[arg(long)]
        vm: VmName,
    },
    /// Prints the path of the host display export socket for the VM.
    DisplaySocket {
        /// The name of the VM.
        #[arg(long)]
        vm: VmName,
    },
    /// Prints the file that QEMU reads with -readconfig to attach the transport device on
    /// `socket`, for a VM whose relay another program serves on that socket.
    SocketConfig {
        /// The socket of the relay. QEMU resolves a relative path against its working directory.
        #[arg(long, value_parser = parse_socket_path)]
        socket: SocketPath,
    },
    /// Prints the paths of the device files that serve lets the relay open, one per line: the node
    /// of the render node that it runs the relay on, after the checks that serve applies to it and
    /// after opening it as this user, then the host files of the character devices of its vendor,
    /// for a VM whose relay another program runs as this user.
    RenderNode(RenderNodeChoice),
    /// Runs the relay on the render node as the service of serve runs it, with the listening
    /// socket of the VM as its standard input, for a VM whose socket another program listens on.
    Relay(Relay),
}

#[derive(Args)]
struct Serve {
    /// The name of the VM, of letters, digits, '_' and '-'. Its socket is /run/ftlproxy-<vm>.sock,
    /// and its units are ftlproxy-relay-<vm>.scope, .socket and .service.
    #[arg(long)]
    vm: VmName,
    /// The group that the VM's QEMU runs in, whose members may connect to the socket.
    #[arg(long, value_parser = NonEmptyStringValueParser::new())]
    qemu_group: String,
    /// Listen on /run/ftlproxy-<vm>.display.sock as well for host display redemption.
    #[arg(long)]
    display_export: bool,
    /// Maximum number of simultaneously live display exports per device generation.
    #[arg(long, requires = "display_export")]
    display_max_exports: Option<NonZeroUsize>,
    /// Maximum total bytes across simultaneously live display buffer exports per device
    /// generation.
    #[arg(long, requires = "display_export")]
    display_max_bytes: Option<NonZeroU64>,
    #[command(flatten)]
    render_node: RenderNodeChoice,
}

#[derive(Args)]
struct Relay {
    #[command(flatten)]
    render_node: RenderNodeChoice,
    /// An inherited listening `AF_UNIX` `SOCK_SEQPACKET` file descriptor for host display
    /// redemption.
    #[arg(long, group = "display_export")]
    display_export_fd: Option<i32>,
    /// Bind a fresh `AF_UNIX` `SOCK_SEQPACKET` listening socket (mode 0600) at this path for host
    /// display redemption.
    #[arg(long, group = "display_export")]
    display_export_socket: Option<PathBuf>,
    /// Maximum number of simultaneously live display exports per device generation.
    #[arg(long)]
    display_max_exports: Option<NonZeroUsize>,
    /// Maximum total bytes across simultaneously live display buffer exports per device
    /// generation.
    #[arg(long)]
    display_max_bytes: Option<NonZeroU64>,
}

impl Relay {
    fn display_args(&self) -> DisplayArgs {
        DisplayArgs {
            export_fd: self.display_export_fd,
            export_socket: self.display_export_socket.clone(),
            max_exports: self.display_max_exports,
            max_bytes: self.display_max_bytes,
        }
    }
}

#[derive(Args)]
struct RenderNodeChoice {
    /// The render node that the relay runs the calls of the guest on, such as
    /// /dev/dri/by-path/pci-<address>-render. Without it, the relay runs on the render node of
    /// this machine when it has exactly one.
    #[arg(long)]
    render_node: Option<PathBuf>,
}

impl RenderNodeChoice {
    fn choose(&self, kernel: &KernelDevices) -> Result<RenderNode, LaunchError> {
        RenderNode::choose(kernel, self.render_node.as_deref())
    }
}

fn main() -> ExitCode {
    let printed = match Cli::parse() {
        Cli::Serve(arguments) => serve(&arguments).map(|never| match never {}),
        Cli::Config { vm } => print_config_file(&vm.transport_device(), io::stdout().lock()),
        Cli::DisplaySocket { vm } => print_display_socket(&vm, io::stdout().lock()),
        Cli::SocketConfig { socket } => {
            print_config_file(&TransportDevice { socket }, io::stdout().lock())
        }
        Cli::RenderNode(choice) => print_usable_render_node(
            &KernelDevices::running(),
            &choice,
            read_drm_driver_name,
            io::stdout().lock(),
        ),
        Cli::Relay(arguments) => run_relay(&arguments).map(|never| match never {}),
    };
    match printed {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_failure("ftlproxy-relay-launcher", &error);
            ExitCode::FAILURE
        }
    }
}

fn serve(arguments: &Serve) -> Result<Infallible, LaunchError> {
    let display_socket = arguments
        .display_export
        .then(|| arguments.vm.display_socket())
        .transpose()
        .map_err(|error| LaunchError::DisplaySocketPath {
            vm: arguments.vm.clone(),
            error,
        })?;
    let kernel = KernelDevices::running();
    let render_node = arguments.render_node.choose(&kernel)?;
    let character_files = character_files(&render_node, &kernel)?;
    let sigterm = SigSet::from_iter([Signal::SIGTERM]);
    sigterm.thread_block().map_err(LaunchError::BlockSigterm)?;
    let relay = RelayProgram::hold()?;
    let display = DisplayArgs {
        export_fd: None,
        export_socket: None,
        max_exports: arguments.display_max_exports,
        max_bytes: arguments.display_max_bytes,
    };
    let served = ServedVm {
        vm: &arguments.vm,
        qemu_group: &arguments.qemu_group,
        display_socket: display_socket.as_ref(),
        render_node: &render_node,
        character_files: &character_files,
        relay_command: relay.command_on(&render_node, &display),
    };
    eprintln!("{}", HostChanges(&served));
    let status = run(BUSCTL, served.scope_arguments(process::id()))?;
    if !status.success() {
        return Err(LaunchError::ScopeRefused {
            vm: arguments.vm.clone(),
            status,
            permission: ScopePermission::from(run_to_stderr(
                PKCHECK,
                manage_units_check_arguments(process::id()),
            )),
        });
    }
    let status = run(SYSTEMD_RUN, served.units_arguments())?;
    if !status.success() {
        return Err(LaunchError::UnitsRefused {
            vm: arguments.vm.clone(),
            status,
        });
    }
    print_config_file(&arguments.vm.transport_device(), io::stdout().lock())?;
    let _only_sigterm_is_awaited = sigterm.wait().map_err(LaunchError::WaitForSigterm)?;
    Err(LaunchError::ScopeStopped {
        vm: arguments.vm.clone(),
        journal: SocketJournal::from(run_to_stderr(
            JOURNALCTL,
            socket_journal_arguments(&arguments.vm),
        )),
    })
}

fn print_config_file(device: &TransportDevice, mut out: impl Write) -> Result<(), LaunchError> {
    out.write_all(device.config_file().as_bytes())
        .and_then(|()| out.flush())
        .map_err(LaunchError::WriteConfigFile)
}

fn print_display_socket(vm: &VmName, mut out: impl Write) -> Result<(), LaunchError> {
    let display_socket = vm
        .display_socket()
        .map_err(|error| LaunchError::DisplaySocketPath {
            vm: vm.clone(),
            error,
        })?;
    out.write_all(display_socket.path().as_os_str().as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush())
        .map_err(LaunchError::WriteDisplaySocket)
}

fn read_drm_driver_name(file: &File) -> io::Result<Vec<u8>> {
    drm_version(file.as_fd())
        .map(|version| version.name)
        .map_err(ftlproxy_executor::io_error)
}

fn print_usable_render_node(
    kernel: &KernelDevices,
    choice: &RenderNodeChoice,
    driver_name: impl FnOnce(&File) -> io::Result<Vec<u8>>,
    mut out: impl Write,
) -> Result<(), LaunchError> {
    let render_node = choice.choose(kernel)?;
    let file = render_node
        .open_as_relay()
        .map_err(LaunchError::RenderNodeUnopenable)?;
    let driver = driver_name(&file).map_err(|error| LaunchError::RenderNodeVersionUnread {
        path: render_node.path().to_owned(),
        error,
    })?;
    let _vendor = pick_vendor(&driver, Vendor::from_drm_name).map_err(|error| {
        LaunchError::RenderNodeDriverUnserved {
            path: render_node.path().to_owned(),
            error,
        }
    })?;
    let character_files = character_files(&render_node, kernel)?;
    iter::once(render_node.path())
        .chain(character_files.iter().map(PathBuf::as_path))
        .try_for_each(|path| {
            out.write_all(path.as_os_str().as_bytes())
                .and_then(|()| out.write_all(b"\n"))
        })
        .and_then(|()| out.flush())
        .map_err(LaunchError::WriteRenderNode)
}

/// The host files of the character devices of the vendor whose driver binds the GPU of
/// `render_node`, which the launcher learns without opening a device file.
fn character_files(
    render_node: &RenderNode,
    kernel: &KernelDevices,
) -> Result<Vec<PathBuf>, LaunchError> {
    let unread = |error| LaunchError::RenderNodeDriverUnread {
        path: render_node.path().to_owned(),
        error,
    };
    let device = fs::metadata(render_node.path()).map_err(unread)?.rdev();
    let driver = kernel.driver(device).map_err(unread)?;
    let Some(vendor) = driver.as_deref().and_then(Vendor::of_character_driver) else {
        return Ok(Vec::new());
    };
    (vendor.character_nodes())
        .map(|(index, _)| vendor.character_file(index, render_node.path()))
        .collect::<Result<_, _>>()
        .map_err(|error| LaunchError::CharacterFileUnknown {
            render_node: render_node.path().to_owned(),
            error,
        })
}

fn run_relay(arguments: &Relay) -> Result<Infallible, LaunchError> {
    let render_node = arguments.render_node.choose(&KernelDevices::running())?;
    let relay = RelayProgram::hold()?;
    let display = arguments.display_args();
    let error = (Command::new(relay.path()))
        .args(RelayProgram::arguments_on(&render_node, &display))
        .exec();
    Err(LaunchError::RunRelay {
        relay: relay.path().to_owned(),
        error,
    })
}

fn parse_socket_path(path: &str) -> Result<SocketPath, SocketPathError> {
    SocketPath::new(PathBuf::from(path))
}

fn run(
    program: &'static str,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<ExitStatus, LaunchError> {
    run_to_stderr(program, arguments).map_err(|error| LaunchError::RunSystemd { program, error })
}

fn run_to_stderr(
    program: &str,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> io::Result<ExitStatus> {
    Command::new(program)
        .args(arguments)
        .stdout(io::stderr())
        .status()
}
