# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  crates,
  cargo,
  ftlproxy,
  ...
}:
let
  sysLintCleanProject = cargo.project "tools/sys-lint-clean" (
    [ "tools/sys-lint-clean" ] ++ crates.sources [ "ftlproxy-causes" ]
  );
  sys-lint-clean = cargo.buildRustPackage sysLintCleanProject { };

  driverModule =
    {
      kernel,
      dir,
      product,
    }:
    (ftlproxy.lib.kbuildModule {
      inherit kernel dir;
      products = [ product ];
      sources = [ "module/driver" ];
    }).overrideAttrs
      (old: {
        nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.jq ];
        env = old.env // {
          FTLPROXY_SYS_LINT_CLEAN = lib.getExe' sys-lint-clean "ftlproxy-sys-lint-clean";
        };
        postBuild = ''
          sh module/driver/check-shim ${dir}/ftlproxy_shim.o
        '';
        passthru = old.passthru // {
          file = old.passthru.files.${product};
        };
      });

  guestModule =
    { kernel }:
    driverModule {
      inherit kernel;
      dir = "module";
      product = "ftlproxy.ko";
    };

  spikeModule =
    { kernel }:
    driverModule {
      inherit kernel;
      dir = "tests/ftlproxy-spike";
      product = "ftlproxy_spike.ko";
    };

  perKernel = package: lib.mapAttrs (_: kernel: package { inherit kernel; }) ftlproxy.kernels;
  module = perKernel guestModule;
  spike-module = perKernel spikeModule;
in
{
  inherit module spike-module sys-lint-clean;
  lib = {
    inherit guestModule;
    cargoProjects.sys-lint-clean = sysLintCleanProject;
  };
  checks =
    lib.mapAttrs' (name: lib.nameValuePair "module-${name}") module
    // lib.mapAttrs' (name: lib.nameValuePair "spike-module-${name}") spike-module;
}
