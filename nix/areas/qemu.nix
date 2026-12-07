# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
let
  qemu-stock = pkgs.qemu_kvm;
  qemu = qemu-stock.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [
      ../patches/qemu-vhost-user-remove-regions-after-reset.patch
      ../patches/qemu-vhost-user-refuse-shmem-while-stopped.patch
      ../patches/qemu-vhost-user-commit-shmem-before-reply.patch
    ];
  });
in
{
  inherit qemu qemu-stock;
  checks = { inherit qemu; };
}
