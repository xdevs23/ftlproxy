# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  ftlproxy,
  ...
}:
let
  guest = {
    _file = ../nixos/guest.nix;
    key = "ftlproxy#nixosModules.guest";
    imports = [
      (import ../nixos/guest.nix { inherit (ftlproxy.lib) guestModule vendorsGuestFor; })
    ];
  };

  nixosGuest =
    kernel: modules:
    pkgs.nixos (
      [
        guest
        {
          boot.kernelPackages = pkgs.linuxPackagesFor kernel;
          hardware.ftlproxy.enable = true;
        }
      ]
      ++ modules
    );

  modulesTreeOfGuest = kernel: (nixosGuest kernel [ ]).config.system.modulesTree;

  checkGuestIndexesModuleAlias =
    name: kernel:
    let
      modulesDir = "${modulesTreeOfGuest kernel}/lib/modules/${kernel.modDirVersion}";
      inherit (ftlproxy.module.${name}) file;
    in
    pkgs.runCommand "ftlproxy-nixos-guest-${name}" { nativeBuildInputs = [ pkgs.kmod ]; } ''
      module=$(modinfo -F name ${file})
      modinfo -F alias ${file} | sed "s/.*/alias & $module/" > aliases
      test -s aliases
      if grep -vxFf ${modulesDir}/modules.alias aliases; then
        exit 1
      fi
      touch "$out"
    '';

  checkGuestRefusesKernelWithoutRust =
    let
      kernel = ftlproxy.kernels.stable.override {
        structuredExtraConfig.RUST = lib.mkForce lib.kernel.no;
      };
    in
    assert lib.assertMsg (
      !(builtins.tryEval (modulesTreeOfGuest kernel).drvPath).success
    ) "nix/areas/nixos-guest.nix: a NixOS guest with ftlproxy accepts a kernel without Rust";
    pkgs.runCommand "ftlproxy-nixos-guest-refuses-kernel-without-rust" { } ''touch "$out"'';

  nixpkgsFlake = (import (pkgs.path + "/flake.nix")).outputs { self = nixpkgsFlake; } // {
    outPath = pkgs.path;
  };

  ownVmFlake =
    pkgs.runCommand "ftlproxy-own-vm-flake"
      {
        nativeBuildInputs = [
          pkgs.pandoc
          pkgs.jq
        ];
      }
      ''
        mkdir "$out"
        pandoc --from gfm --to json ${../../README.md} |
          jq --raw-output --exit-status --arg section quickstart '
            .blocks
            | .[(map(.t == "Header" and .c[1][0] == $section) | index(true) // error("README.md has no section \($section)")) + 1:]
            | .[:(map(.t == "Header") | index(true))]
            | map(select(.t == "CodeBlock" and .c[0][1] == ["nix"]))
            | if length == 1 then .[0].c[1] else error("the section has \(length) code blocks in Nix") end
          ' > "$out/flake.nix"
        cp ${../fixtures/own-vm/configuration.nix} "$out/configuration.nix"
      '';

  checkOwnVmGuest =
    let
      flake = import "${ownVmFlake}/flake.nix";
      inputs.ftlproxy = ftlproxy // {
        inputs.nixpkgs = nixpkgsFlake;
      };
      followed =
        path:
        lib.attrByPath (lib.intersperse "inputs" (lib.splitString "/" path))
          (throw "nix/areas/nixos-guest.nix: the input nixpkgs of the README flake follows ${path}, which is not an input of this check; make it follow ftlproxy/nixpkgs")
          inputs;
      nixpkgsFollows =
        flake.inputs.nixpkgs.follows
          or (throw "nix/areas/nixos-guest.nix: the input nixpkgs of the README flake follows no other input; make it follow ftlproxy/nixpkgs, so that a guest built from it uses the nixpkgs of this repository");
      outputs = flake.outputs {
        nixpkgs = followed nixpkgsFollows;
        inherit (inputs) ftlproxy;
      };
      system = outputs.nixosConfigurations.my-vm;
      ownPackagesSystem = system.extendModules {
        modules = [
          {
            nixpkgs.overlays = [
              (_: prev: {
                stdenv = prev.stdenvAdapters.addAttrsToDerivation { ftlproxyOwnPackages = true; } prev.stdenv;
              })
            ];
          }
        ];
      };
      drvPaths = map (package: package.drvPath);
      ownDrivers = drvPaths (ftlproxy.lib.vendorsGuestFor ownPackagesSystem.pkgs).drivers;
    in
    assert lib.assertMsg
      (drvPaths ownPackagesSystem.config.hardware.graphics.extraPackages == ownDrivers)
      "nix/areas/nixos-guest.nix: the guest of the README flake does not get the vendor drivers built from its own packages";
    assert lib.assertMsg
      (lib.all (driver: !lib.elem driver (drvPaths ftlproxy.lib.vendorsGuest.drivers)) ownDrivers)
      "nix/areas/nixos-guest.nix: the guest with packages of its own builds its vendor drivers as this repository does";
    pkgs.runCommand "ftlproxy-nixos-guest-own-vm" {
      toplevel = builtins.unsafeDiscardStringContext system.config.system.build.toplevel.drvPath;
    } ''touch "$out"'';
in
{
  nixosModules = { inherit guest; };
  lib = { inherit nixosGuest; };
  checks =
    lib.mapAttrs' (
      name: kernel: lib.nameValuePair "nixos-guest-${name}" (checkGuestIndexesModuleAlias name kernel)
    ) ftlproxy.kernels
    // {
      nixos-guest-own-vm = checkOwnVmGuest;
      nixos-guest-refuses-kernel-without-rust = checkGuestRefusesKernelWithoutRust;
    };
}
