# SPDX-License-Identifier: GPL-3.0-only

{
  nixpkgs ? import ./nixpkgs.nix,
  system ? builtins.currentSystem,
  root ? ../.,
  sourceDate ? throw "nix/default.nix: pass sourceDate, the source commit date in seconds",
}:
let
  compilersBuiltWithPrebuiltRelease = [
    "cargo-bootstrap"
    "ghc-binary"
    "go"
    "rustc-bootstrap"
    "rustc-bootstrap-wrapper"
    "temurin-bin"
  ];

  pkgs = import nixpkgs {
    inherit system;
    config = {
      allowUnfree = false;
      allowNonSource = false;
      allowNonSourcePredicate =
        package:
        builtins.elem (package.pname or (builtins.parseDrvName package.name).name
        ) compilersBuiltWithPrebuiltRelease;
    };
  };
  inherit (pkgs) lib;
  source = import ./source.nix { inherit lib root; };
  crates = import ./crates.nix { inherit lib; };
  cargo = import ./cargo.nix { inherit pkgs source; };
  buildPlatforms = {
    dynamicGlibc = pkgs;
    staticMusl = pkgs.pkgsStatic;
  };

  areaFiles = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".nix" name) (
    builtins.readDir ./areas
  );
  areas = lib.mapAttrsToList (
    name: _:
    import (./areas + "/${name}") {
      inherit
        pkgs
        lib
        source
        crates
        cargo
        buildPlatforms
        ftlproxy
        sourceDate
        ;
    }
  ) areaFiles;

  merge =
    path: values:
    if lib.length values == 1 then
      lib.head values
    else if lib.all (value: lib.isAttrs value && !lib.isDerivation value) values then
      lib.zipAttrsWith (name: merge "${path}.${name}") values
    else
      throw "nix/areas: more than one area defines ${path}";

  ftlproxy = lib.zipAttrsWith merge areas;
in
ftlproxy
