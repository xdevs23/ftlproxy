# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
let
  stableKernelPackagesAttribute = "linuxPackages_latest";
  kernelPackagesAttributes = {
    stable = stableKernelPackagesAttribute;
    k7_3 = "linuxPackages_7_3";
  };
in
{
  kernels = builtins.mapAttrs (_: attribute: pkgs.${attribute}.kernel) kernelPackagesAttributes;

  lib = {
    inherit stableKernelPackagesAttribute kernelPackagesAttributes;

    kdir = kernel: "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build";
  };
}
