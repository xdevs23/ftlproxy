# SPDX-License-Identifier: GPL-3.0-only

{ lib, ... }:
{
  nixpkgs.hostPlatform = "x86_64-linux";
  boot.loader.grub.device = "nodev";
  fileSystems."/" = {
    device = "/dev/vda1";
    fsType = "ext4";
  };
  system.stateVersion = lib.trivial.release;
}
