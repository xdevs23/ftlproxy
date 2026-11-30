// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use clap::Parser;
use ftlproxy_qemu::{SocketPath, SocketPathError, TransportDevice};
use ftlproxy_render_nodes::{
    FoundRenderNode, KernelDevices, RenderNodeRefused, RenderNodeUnchosen,
};
use ftlproxy_report::NextStep;
use nix::sys::stat::{major, minor};
use tempfile::TempDir;

use crate::launch_error::LaunchError;
use crate::render_node::RenderNode;
use crate::transient_units::{
    HostChanges, ScopePermission, ServedVm, scope_unit, service_unit, socket_journal_arguments,
    socket_unit,
};
use crate::vm_name::{VmName, VmNameError};
use crate::{Cli, print_config_file, print_usable_render_node};

const LISTED_DEVICE: &str = "/dev/null";

const SECOND_LISTED_DEVICE: &str = "/dev/full";

const UNLISTED_DEVICE: &str = "/dev/zero";

struct KernelTree {
    dir: TempDir,
}

impl KernelTree {
    fn empty() -> KernelTree {
        let tree = KernelTree {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(tree.nodes()).unwrap();
        tree
    }

    fn listing(class: &str, node: &str) -> KernelTree {
        let tree = KernelTree::empty();
        tree.list(LISTED_DEVICE, class, node);
        tree
    }

    fn list(&self, device: &str, class: &str, node: &str) {
        let number = fs::metadata(device).unwrap().rdev();
        let entry = self
            .sysfs()
            .join(format!("dev/char/{}:{}", major(number), minor(number)));
        fs::create_dir_all(&entry).unwrap();
        symlink(format!("../../../class/{class}"), entry.join("subsystem")).unwrap();
        fs::write(entry.join("uevent"), format!("DEVNAME={node}\n")).unwrap();
    }

    fn sysfs(&self) -> PathBuf {
        self.dir.path().join("sys")
    }

    fn nodes(&self) -> PathBuf {
        self.dir.path().join("dev")
    }

    fn link_node(&self, node: &str, device: &str) {
        let path = self.nodes().join(node);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(device, &path).unwrap();
    }

    fn link_elsewhere(&self, link: &str, device: &str) -> String {
        let path = self.dir.path().join(link);
        symlink(device, &path).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn choose(&self, given: Option<&str>) -> Result<RenderNode, LaunchError> {
        let (sysfs, nodes) = (self.sysfs(), self.nodes());
        RenderNode::choose(
            &KernelDevices {
                sysfs: &sysfs,
                nodes: &nodes,
            },
            given.map(Path::new),
        )
    }
}

fn render_node_tree() -> (KernelTree, RenderNode) {
    let tree = KernelTree::listing("drm", "dri/renderD128");
    tree.link_node("dri/renderD128", LISTED_DEVICE);
    let render_node = tree.choose(Some(LISTED_DEVICE)).unwrap();
    (tree, render_node)
}

fn arguments(texts: &[&str]) -> Vec<OsString> {
    texts.iter().map(OsString::from).collect()
}

#[test]
fn a_vm_name_with_a_character_that_names_another_socket_or_unit_is_refused() {
    for name in ["", "a b", "a/b", "win11.socket", "a@b"] {
        assert!(
            matches!(name.parse::<VmName>(), Err(VmNameError::Characters)),
            "{name:?}"
        );
    }
}

#[test]
fn the_vm_name_after_the_longest_is_refused_for_the_address_of_its_socket() {
    let name = |length: usize| "v".repeat(length);
    let longest = (1..=usize::from(u8::MAX))
        .map(name)
        .take_while(|name| name.parse::<VmName>().is_ok())
        .last()
        .unwrap();

    assert!(matches!(
        format!("{longest}v").parse::<VmName>(),
        Err(VmNameError::SocketPath(
            SocketPathError::TooLongForSocketAddress { .. }
        ))
    ));
}

#[test]
fn a_link_to_a_render_node_leads_to_the_path_of_its_node_which_its_sandbox_allows() {
    let (tree, _) = render_node_tree();
    let link = tree.link_elsewhere("pci render node", LISTED_DEVICE);
    let render_node = tree.choose(Some(&link)).unwrap();
    let vm = "blender".parse::<VmName>().unwrap();
    let served = ServedVm {
        vm: &vm,
        qemu_group: "kvm",
        render_node: &render_node,
        relay_command: arguments(&["/bin/ftlproxy-relay"]),
    };

    assert_eq!(render_node.path(), tree.nodes().join("dri/renderD128"));
    assert!(served.units_arguments().contains(&OsString::from(format!(
        "--property=DeviceAllow={} rw",
        render_node.path().display()
    ))));
}

#[test]
fn without_a_given_render_node_the_only_one_is_chosen_and_none_or_several_are_refused() {
    let none = KernelTree::empty().choose(None);
    assert!(
        matches!(
            &none,
            Err(LaunchError::RenderNodeUnchosen(RenderNodeUnchosen::NoNode(
                _
            )))
        ),
        "{none:?}"
    );

    let (tree, _) = render_node_tree();
    let only = tree.choose(None).unwrap();
    assert_eq!(only.path(), tree.nodes().join("dri/renderD128"));
    assert_eq!(only.group(), fs::metadata(LISTED_DEVICE).unwrap().gid());

    tree.list(SECOND_LISTED_DEVICE, "drm", "dri/renderD129");
    tree.link_node("dri/renderD129", SECOND_LISTED_DEVICE);
    let several = tree.choose(None);
    assert!(
        matches!(
            &several,
            Err(LaunchError::RenderNodeUnchosen(RenderNodeUnchosen::SeveralNodes(nodes)))
                if nodes.iter().map(FoundRenderNode::path).eq([
                    tree.nodes().join("dri/renderD128"),
                    tree.nodes().join("dri/renderD129"),
                ])
        ),
        "{several:?}"
    );
}

#[test]
fn a_given_render_node_is_inspected_and_refused_with_its_own_next_step() {
    let (tree, _) = render_node_tree();

    let refused = tree.choose(Some(UNLISTED_DEVICE)).unwrap_err();

    assert!(
        matches!(
            &refused,
            LaunchError::RenderNodeRefused(RenderNodeRefused::NoKernelDevice(_))
        ),
        "{refused:?}"
    );
    assert!(refused.next_step().contains("--render-node"));
}

#[test]
fn the_socket_and_the_scope_stop_together_and_the_units_unload_and_end_with_the_relay() {
    let vm = "blender".parse::<VmName>().unwrap();
    let (_tree, render_node) = render_node_tree();
    let relay = arguments(&["/bin/ftlproxy-relay", "--executor", "node:/dev/null"]);
    let served = ServedVm {
        vm: &vm,
        qemu_group: "kvm",
        render_node: &render_node,
        relay_command: relay.clone(),
    };
    let scope = scope_unit(&vm);
    let units = served.units_arguments();

    assert!(served.scope_arguments(1).contains(&scope));
    assert!(units.contains(&OsString::from(format!(
        "--socket-property=BindsTo={scope}"
    ))));
    assert!(units.contains(&OsString::from("--collect")));
    assert!(units.ends_with(&[&[OsString::from("--")], &relay[..]].concat()));
}

#[test]
fn the_host_changes_name_each_unit_the_socket_the_groups_and_the_device() {
    let vm = "my-vm".parse::<VmName>().unwrap();
    let (_tree, render_node) = render_node_tree();
    let served = ServedVm {
        vm: &vm,
        qemu_group: "kvm",
        render_node: &render_node,
        relay_command: arguments(&["/bin/ftlproxy-relay"]),
    };

    let told = HostChanges(&served).to_string();

    for unit in [scope_unit(&vm), socket_unit(&vm), service_unit(&vm)] {
        assert!(told.contains(&unit), "{unit} in {told}");
    }
    assert!(told.contains("/run/ftlproxy-my-vm.sock"), "{told}");
    assert!(told.contains("the group kvm"), "{told}");
    assert!(
        told.contains(&format!("the group with the id {}", render_node.group())),
        "{told}"
    );
    assert!(
        told.contains(&render_node.path().display().to_string()),
        "{told}"
    );
}

#[test]
fn the_socket_of_a_vm_lies_in_run_itself() {
    let vm = "blender".parse::<VmName>().unwrap();

    assert_eq!(vm.socket().path(), Path::new("/run/ftlproxy-blender.sock"));
}

#[test]
fn the_serve_subcommand_needs_only_the_vm_and_the_group_of_its_qemu() {
    let Cli::Serve(serve) = Cli::try_parse_from([
        "ftlproxy-relay-launcher",
        "serve",
        "--vm",
        "win11",
        "--qemu-group",
        "kvm",
    ])
    .unwrap() else {
        panic!("the arguments name the serve subcommand");
    };

    assert_eq!(serve.qemu_group, "kvm");
    assert!(serve.render_node.render_node.is_none());
}

#[test]
fn the_config_subcommand_prints_only_the_device_file_of_its_vm() {
    let Cli::Config { vm } =
        Cli::try_parse_from(["ftlproxy-relay-launcher", "config", "--vm", "win11"]).unwrap()
    else {
        panic!("the arguments name the config subcommand");
    };
    let mut printed = Vec::new();

    print_config_file(&vm.transport_device(), &mut printed).unwrap();

    let win11 = "win11".parse::<VmName>().unwrap();
    assert_eq!(printed, win11.transport_device().config_file().into_bytes());
}

#[test]
fn the_render_node_subcommand_prints_the_path_of_the_render_node_that_it_opened() {
    let (tree, render_node) = render_node_tree();
    let Cli::RenderNode(choice) = Cli::try_parse_from([
        "ftlproxy-relay-launcher",
        "render-node",
        "--render-node",
        LISTED_DEVICE,
    ])
    .unwrap() else {
        panic!("the arguments name the render-node subcommand");
    };
    let (sysfs, nodes) = (tree.sysfs(), tree.nodes());
    let kernel = KernelDevices {
        sysfs: &sysfs,
        nodes: &nodes,
    };
    let mut printed = Vec::new();

    print_usable_render_node(&kernel, &choice, |_| Ok(b"xe".to_vec()), &mut printed).unwrap();

    let expected = format!("{}\n", render_node.path().display());
    assert_eq!(printed, expected.into_bytes());
}

#[test]
fn the_socket_config_subcommand_prints_the_device_file_on_the_socket_it_names() {
    let Cli::SocketConfig { socket } = Cli::try_parse_from([
        "ftlproxy-relay-launcher",
        "socket-config",
        "--socket",
        "relay.sock",
    ])
    .unwrap() else {
        panic!("the arguments name the socket-config subcommand");
    };
    let mut printed = Vec::new();

    print_config_file(&TransportDevice { socket }, &mut printed).unwrap();

    let relay_socket = SocketPath::new(PathBuf::from("relay.sock")).unwrap();
    let expected = TransportDevice {
        socket: relay_socket,
    };
    assert_eq!(printed, expected.config_file().into_bytes());
}

#[test]
fn the_socket_config_subcommand_refuses_a_socket_path_that_qemu_would_read_otherwise() {
    let refused = Cli::try_parse_from([
        "ftlproxy-relay-launcher",
        "socket-config",
        "--socket",
        "relay\n.sock",
    ]);

    assert!(refused.is_err());
}

#[test]
fn the_journal_printed_once_the_scope_stops_is_of_the_latest_run_of_the_socket() {
    let vm = "blender".parse::<VmName>().unwrap();

    assert_eq!(
        socket_journal_arguments(&vm),
        [
            "--unit=ftlproxy-relay-blender.socket",
            "--invocation=0",
            "--no-pager"
        ]
    );
}

fn exited_with(code: i32) -> ExitStatus {
    ExitStatus::from_raw(code << 8)
}

#[test]
fn the_exit_status_of_pkcheck_tells_what_polkit_decides() {
    assert!(matches!(
        ScopePermission::from(Ok(exited_with(0))),
        ScopePermission::Granted
    ));
    assert!(matches!(
        ScopePermission::from(Ok(exited_with(1))),
        ScopePermission::Denied
    ));
    assert!(matches!(
        ScopePermission::from(Ok(exited_with(2))),
        ScopePermission::NeedsAuthentication
    ));
    assert!(matches!(
        ScopePermission::from(Ok(exited_with(127))),
        ScopePermission::Untold(_)
    ));
}

#[test]
fn a_refused_scope_names_sudo_only_when_polkit_needs_authentication() {
    let refusal = |permission| {
        LaunchError::ScopeRefused {
            vm: "blender".parse().unwrap(),
            status: exited_with(1),
            permission,
        }
        .next_step()
    };
    let needs_authentication = refusal(ScopePermission::NeedsAuthentication);
    let granted = refusal(ScopePermission::Granted);
    let denied = refusal(ScopePermission::Denied);

    assert!(needs_authentication.contains("sudo"));
    assert!(!needs_authentication.contains("another launcher"));
    assert!(granted.contains("another launcher"));
    assert!(!granted.contains("sudo"));
    assert!(!denied.contains("sudo"));
    assert!(!denied.contains("another launcher"));
}
