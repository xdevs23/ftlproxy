# ftlproxy

Forwards host GPUs into virtual machines by presenting a virtual GPU in the guest and forwarding
its driver ioctls over vhost-user to a host relay.

## License

The kernel modules and kbuild rules are GPL-2.0-only. Crates compiled into the guest kernel module
are GPL-2.0-only OR GPL-3.0-only. Everything else is GPL-3.0-only. Each file carries an SPDX
identifier or inherits its crate's license, and patches in `nix/patches/` carry their own. License
texts are in `LICENSES/`.

The Blender test renders the demo scene Classroom by Christophe Seux, listed as CC0 at
<https://www.blender.org/download/demo-files/> (checked on 2026-10-24).
