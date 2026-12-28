# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  crates,
  cargo,
  ftlproxy,
  ...
}:
let
  vendors = lib.mapAttrs (_: vendor: vendor.uapi) ftlproxy.lib.vendors;

  flagged =
    flag:
    lib.concatMap (value: [
      flag
      value
    ]);

  layouts = lib.concatMap (vendor: vendor.layouts) (lib.attrValues vendors);

  selections = map (layout: layout.selection) layouts;

  uapiArguments = lib.escapeShellArgs (
    [
      "uapi"
      "${uapiHeaders}/include"
    ]
    ++ lib.concatLists (
      lib.mapAttrsToList (
        module: vendor:
        [
          "--vendor"
          module
          vendor.header
          vendor.ioctlPrefix
        ]
        ++ flagged "--include" vendor.include
        ++ flagged "--define" vendor.defines
      ) vendors
    )
    ++ lib.concatMap (layout: [
      "--layouts"
      layout.root
      layout.selection
    ]) layouts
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
        src = source.only "ftlproxy-uapi-selections" selections;
        nativeBuildInputs = [
          generator
          pkgs.rustPlatform.bindgenHook
        ];
        passthru = {
          generatorArguments = uapiArguments;
          repositoryInputs = selections;
        };
      }
      ''
        cd "$src"
        ftlproxy-uapi-gen "$out" ${uapiArguments}
      '';
}
