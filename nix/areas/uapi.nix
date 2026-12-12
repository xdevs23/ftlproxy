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
  vendors = lib.mapAttrs (_: vendor: vendor.uapi) ftlproxy.lib.vendors;

  uapiArguments = lib.escapeShellArgs (
    [
      "uapi"
      "${uapiHeaders}/include"
    ]
    ++ lib.concatLists (
      lib.mapAttrsToList (module: vendor: [
        "--vendor"
        module
        vendor.header
        vendor.ioctlPrefix
      ]) vendors
    )
  );

  # nixpkgs moves linuxHeaders to the series of linux_latest
  # (pkgs/os-specific/linux/kernel-headers/default.nix, checked on 2026-11-26).
  uapiHeaders =
    let
      inherit (pkgs.linuxHeaders) version;
      stable = ftlproxy.kernels.stable.version;
    in
    assert lib.assertMsg (lib.versions.majorMinor version == lib.versions.majorMinor stable)
      "ftlproxy: the uAPI headers of nixpkgs are Linux ${version}, but the stable kernel is ${stable}; lock a nixpkgs whose linuxHeaders has the series of its stable kernel";
    pkgs.linuxHeaders;

  project = cargo.project "tools/uapi-gen" (
    [ "tools/uapi-gen" ] ++ crates.sources [ "ftlproxy-causes" ]
  );

  generator = cargo.buildRustPackage project {
    nativeBuildInputs = [ pkgs.rustPlatform.bindgenHook ];
  };

  generatorCargoConfig = (pkgs.formats.toml { }).generate "config.toml" {
    source.crates-io.replace-with = "vendored";
    source.vendored.directory = "${generator.cargoDeps}";
  };
in
{
  lib.cargoProjects.uapi-gen = project;

  lib.uapiGenerator = {
    inherit project;
    package = generator;
    cargoConfig = generatorCargoConfig;
  };

  uapi-src =
    pkgs.runCommand "ftlproxy-uapi-src-${uapiHeaders.version}"
      {
        nativeBuildInputs = [
          generator
          pkgs.rustPlatform.bindgenHook
        ];
        passthru = {
          generatorArguments = uapiArguments;
          repositoryInputs = [ ];
        };
      }
      ''
        ftlproxy-uapi-gen "$out" ${uapiArguments}
      '';
}
