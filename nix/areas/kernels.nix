# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
let
  stableKernelPackagesAttribute = "linuxPackages_latest";
in
{
  kernels.stable = pkgs.${stableKernelPackagesAttribute}.kernel;

  lib = {
    inherit stableKernelPackagesAttribute;

    kdir = kernel: "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build";
  };
}
