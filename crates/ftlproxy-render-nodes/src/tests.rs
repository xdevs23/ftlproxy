// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::fs::symlink;

use super::*;

fn list(root: &Path, device: &str, class: &str, node: &str) {
    let number = fs::metadata(device).unwrap().rdev();
    let entry = (root.join("sys")).join(format!("dev/char/{}:{}", major(number), minor(number)));
    fs::create_dir_all(&entry).unwrap();
    symlink(format!("../../../class/{class}"), entry.join("subsystem")).unwrap();
    fs::write(entry.join("uevent"), format!("DEVNAME={node}\n")).unwrap();
}

fn link(root: &Path, node: &str, device: &str) {
    let path = root.join("dev").join(node);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    symlink(device, path).unwrap();
}

fn kernel_tree(root: &Path, listed: &[(&str, &str, &str)]) {
    for (device, class, node) in listed {
        list(root, device, class, node);
        link(root, node, device);
    }
}

fn render_node_at(root: &Path, path: &Path) -> Result<FoundRenderNode, RenderNodeRefused> {
    let (sysfs, nodes) = (root.join("sys"), root.join("dev"));
    KernelDevices {
        sysfs: &sysfs,
        nodes: &nodes,
    }
    .render_node_at(path)
}

#[test]
fn the_render_nodes_are_the_listed_render_nodes_of_drm_in_the_order_of_their_paths() {
    let root = tempfile::tempdir().unwrap();
    let (sysfs, nodes) = (root.path().join("sys"), root.path().join("dev"));
    let kernel = KernelDevices {
        sysfs: &sysfs,
        nodes: &nodes,
    };
    assert_eq!(kernel.render_nodes().unwrap(), Vec::new());
    kernel_tree(
        root.path(),
        &[
            ("/dev/zero", "drm", "dri/renderD129"),
            ("/dev/null", "drm", "dri/renderD128"),
            ("/dev/full", "drm", "dri/card0"),
        ],
    );
    fs::create_dir(nodes.join("dri/by-path")).unwrap();
    fs::write(nodes.join("dri/renderD130"), "").unwrap();
    let null = fs::metadata("/dev/null").unwrap();
    let null_device = kernel.char_device_entry(null.rdev()).join("device");
    fs::create_dir(&null_device).unwrap();
    fs::write(
        null_device.join("uevent"),
        "PCI_ID=1234:ABCD\nPCI_SLOT_NAME=0000:03:00.0\n",
    )
    .unwrap();
    let found = |node: &str, device: &str, pci_address: Option<&str>| FoundRenderNode {
        path: nodes.join(node),
        group: fs::metadata(device).unwrap().gid(),
        pci_address: pci_address.map(str::to_owned),
    };

    assert_eq!(
        kernel.render_nodes().unwrap(),
        [
            found("dri/renderD128", "/dev/null", Some("0000:03:00.0")),
            found("dri/renderD129", "/dev/zero", None),
        ]
    );
}

#[test]
fn the_only_render_node_is_chosen_and_several_are_listed_in_order_with_their_pci_addresses() {
    let dir = PathBuf::from("/dev/dri");
    let found = |name: &str, pci_address: Option<&str>| FoundRenderNode {
        path: dir.join(name),
        group: 303,
        pci_address: pci_address.map(str::to_owned),
    };
    let none = only_one(Vec::new(), dir.clone()).err();
    assert!(
        matches!(&none, Some(RenderNodeUnchosen::NoNode(empty)) if *empty == dir),
        "{none:?}"
    );
    let one = only_one(vec![found("renderD129", None)], dir.clone());
    assert_eq!(one.unwrap(), found("renderD129", None));
    let both = [
        found("renderD128", Some("0000:03:00.0")),
        found("renderD129", None),
    ];
    let several = only_one(both.to_vec(), dir.clone()).unwrap_err();

    assert!(
        matches!(&several, RenderNodeUnchosen::SeveralNodes(nodes) if *nodes == both),
        "{several:?}"
    );
    assert_eq!(
        several.to_string(),
        "this machine has several render nodes: /dev/dri/renderD128 (PCI 0000:03:00.0), \
         /dev/dri/renderD129"
    );
}

#[test]
fn a_given_path_that_is_missing_or_no_character_device_is_refused() {
    let root = tempfile::tempdir().unwrap();
    list(root.path(), "/dev/null", "drm", "dri/renderD128");

    let missing = render_node_at(root.path(), &root.path().join("dev/dri/renderD128"));
    assert!(
        matches!(missing, Err(RenderNodeRefused::Read { .. })),
        "{missing:?}"
    );
    let directory = render_node_at(root.path(), root.path());
    assert!(
        matches!(directory, Err(RenderNodeRefused::NotCharacterDevice(_))),
        "{directory:?}"
    );
}

#[test]
fn a_given_character_device_that_sysfs_does_not_list_is_refused() {
    let root = tempfile::tempdir().unwrap();
    kernel_tree(root.path(), &[("/dev/null", "drm", "dri/renderD128")]);

    let unlisted = render_node_at(root.path(), Path::new("/dev/zero"));

    assert!(
        matches!(unlisted, Err(RenderNodeRefused::NoKernelDevice(_))),
        "{unlisted:?}"
    );
}

#[test]
fn a_given_primary_node_of_drm_or_device_of_another_class_is_refused() {
    for (class, node) in [("drm", "dri/card0"), ("mem", "null")] {
        let root = tempfile::tempdir().unwrap();
        kernel_tree(root.path(), &[("/dev/null", class, node)]);

        let refused = render_node_at(root.path(), Path::new("/dev/null"));

        assert!(
            matches!(refused, Err(RenderNodeRefused::NotRenderNode(_))),
            "{class} {node}: {refused:?}"
        );
    }
}

#[test]
fn a_given_link_to_a_render_node_leads_to_the_render_node_at_the_path_of_its_node() {
    let root = tempfile::tempdir().unwrap();
    kernel_tree(root.path(), &[("/dev/null", "drm", "dri/renderD128")]);
    let by_path = root.path().join("pci render node");
    symlink("/dev/null", &by_path).unwrap();

    let found = render_node_at(root.path(), &by_path).unwrap();

    assert_eq!(
        found,
        FoundRenderNode {
            path: root.path().join("dev/dri/renderD128"),
            group: fs::metadata("/dev/null").unwrap().gid(),
            pci_address: None,
        }
    );
}

#[test]
fn a_given_render_node_whose_node_path_holds_nothing_or_another_device_is_refused() {
    let root = tempfile::tempdir().unwrap();
    list(root.path(), "/dev/null", "drm", "dri/renderD128");
    let null = Path::new("/dev/null");
    let unread = render_node_at(root.path(), null);
    assert!(
        matches!(unread, Err(RenderNodeRefused::ReadKernelPath { .. })),
        "{unread:?}"
    );

    link(root.path(), "dri/renderD128", "/dev/zero");
    let elsewhere = render_node_at(root.path(), null);

    assert!(
        matches!(
            &elsewhere,
            Err(RenderNodeRefused::NotAtKernelPath { kernel_path, .. })
                if *kernel_path == root.path().join("dev/dri/renderD128")
        ),
        "{elsewhere:?}"
    );
}
