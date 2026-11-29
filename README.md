# ftlproxy

Forwards a host GPU into virtual machines. A Rust kernel module in the guest presents the host's
GPU and forwards the ioctls of its DRM driver over vhost-user to a relay on the host, which runs
them on the host's render node.

## Features

- Vulkan, OpenGL, OpenCL, Level Zero and video decoding in the guest, through its stock userspace
  drivers
- A vendor-neutral core with one crate per DRM driver; the first is `xe`, for recent Intel GPUs
- A NixOS guest module that adds the kernel module and the vendor's userspace drivers
- A launcher that installs nothing on the host and runs one sandboxed relay per QEMU run
- Attaches to QEMU through a `-readconfig` file

## Benefits

The host keeps its GPU and its display: no passthrough, no SR-IOV and no change to the host's
drivers. Programs in the guest, such as Blender's Cycles, run unmodified.

## Quickstart

On the host, start the launcher for the VM `<vm>` and leave it running while the VM runs:

    sudo "$(nix build --no-link --print-out-paths \
      'git+https://<repository>?rev=<rev>#ftlproxy-relay-launcher')/bin/ftlproxy-relay-launcher" \
      serve --vm <vm> --qemu-group <group of QEMU> > <vm>.conf

Build the guest from the same revision:

```nix
{
  inputs.nixpkgs.follows = "ftlproxy/nixpkgs";
  inputs.ftlproxy.url = "git+https://<repository>?rev=<rev>";

  outputs =
    { nixpkgs, ftlproxy, ... }:
    {
      nixosConfigurations.my-vm = nixpkgs.lib.nixosSystem {
        modules = [
          ./configuration.nix
          ftlproxy.nixosModules.guest
          (
            { pkgs, ... }:
            {
              hardware.ftlproxy.enable = true;
              hardware.ftlproxy.vendorDrivers.enable = true;
              boot.kernelPackages = pkgs.linuxPackages_latest;
            }
          )
        ];
      };
    };
}
```

Start the VM with shared memfd RAM:

    qemu-system-x86_64 -machine q35,accel=kvm,memory-backend=ram -m 8G \
      -object memory-backend-memfd,id=ram,size=8G,share=on \
      -readconfig <vm>.conf \
      ...

## License

The kernel modules and the kbuild rules are GPL-2.0-only. The crates compiled into the guest
kernel module are GPL-2.0-only OR GPL-3.0-only, so that both the module and the host programs can
include them. Everything else is GPL-3.0-only. Each file names its license in an SPDX identifier or
has the license of its crate, and each patch in `nix/patches/` names its own. The texts are in
`LICENSES/`.

The Blender test renders the demo scene Classroom by Christophe Seux, which
<https://www.blender.org/download/demo-files/> lists as CC0 (checked on 2026-10-24).
