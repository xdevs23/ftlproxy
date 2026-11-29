# SPDX-License-Identifier: GPL-3.0-only

{ lib, ftlproxy, ... }:
let
  core-kbuild = lib.mapAttrs (
    _: kernel:
    ftlproxy.lib.kbuildModule {
      inherit kernel;
      dir = "tests/kbuild-core";
      products = [ "ftlproxy_core_check.ko" ];
    }
  ) ftlproxy.kernels;
in
{
  inherit core-kbuild;
  checks = lib.mapAttrs' (name: lib.nameValuePair "core-kbuild-${name}") core-kbuild;
}
