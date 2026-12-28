# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  ftlproxy,
  ...
}:
let
  vendorOptions =
    let
      inherit (lib) mkOption types;
      strings = mkOption { type = types.listOf types.str; };
      packages = mkOption { type = types.listOf types.package; };
      layoutSelection = types.submodule {
        options = {
          root = mkOption { type = types.str; };
          selection = mkOption { type = types.str; };
        };
      };
      levelZeroDriver = types.submodule {
        options = {
          package = mkOption { type = types.package; };
          library = mkOption { type = types.str; };
        };
      };
    in
    {
      options = {
        packages = mkOption { type = types.lazyAttrsOf types.package; };
        uapi = {
          header = mkOption { type = types.str; };
          ioctlPrefix = mkOption { type = types.str; };
          include = mkOption {
            type = types.listOf types.str;
            default = [ ];
          };
          defines = mkOption {
            type = types.listOf types.str;
            default = [ ];
          };
          layouts = mkOption {
            type = types.listOf layoutSelection;
            default = [ ];
          };
        };
        guest = {
          kernelModules = strings;
          mesa = {
            galliumDrivers = strings;
            vulkanDrivers = strings;
            galliumVa = mkOption { type = types.bool; };
          };
          drivers = packages;
          programs = packages;
          vulkanIcds = strings;
          blender = mkOption { type = types.package; };
          levelZeroDrivers = mkOption { type = types.listOf levelZeroDriver; };
          media = { inherit packages; };
          environment = mkOption {
            type = types.attrsOf types.str;
            default = { };
          };
          copyingEnvironment = mkOption { type = types.attrsOf types.str; };
        };
      };
    };

  evalVendor =
    pkgs: file:
    let
      inherit
        (lib.evalModules {
          modules = [
            vendorOptions
            file
          ];
          specialArgs = { inherit pkgs ftlproxy; };
        })
        config
        ;
    in
    {
      inherit (config) packages uapi guest;
    };

  readVendors =
    {
      pkgs,
      directory,
      layers,
    }:
    let
      files = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".nix" name) (
        builtins.readDir directory
      );
      vendors = lib.mapAttrs' (
        file: _: lib.nameValuePair (lib.removeSuffix ".nix" file) (evalVendor pkgs (directory + "/${file}"))
      ) files;
      fileNames = lib.attrNames vendors;
      layerNames = lib.attrNames layers.vendors;
    in
    assert lib.assertMsg (fileNames == layerNames)
      "nix/areas/vendors.nix: ${toString directory} has the vendors ${toString fileNames}, and [vendors] of layers.toml has ${toString layerNames}";
    vendors;

  joinPackages =
    vendors:
    lib.foldlAttrs (
      joined: name: vendor:
      let
        taken = lib.intersectLists (lib.attrNames joined) (lib.attrNames vendor.packages);
      in
      assert lib.assertMsg (taken == [ ])
        "nix/areas/vendors.nix: the vendor ${name} defines the packages ${toString taken} of another vendor";
      joined // vendor.packages
    ) { } vendors;

  joinValues =
    what: values:
    let
      distinct = lib.unique values;
    in
    assert lib.assertMsg (
      lib.length distinct == 1
    ) "nix/areas/vendors.nix: the vendors give ${what} the values ${toString distinct}";
    lib.head distinct;

  joinEnvironments = lib.zipAttrsWith (name: joinValues "the variable ${name}");

  joinGuests =
    vendors:
    let
      guests = map (vendor: vendor.guest) (lib.attrValues vendors);
      join = field: lib.concatMap field guests;
    in
    {
      kernelModules = join (guest: guest.kernelModules);
      mesa = {
        galliumDrivers = join (guest: guest.mesa.galliumDrivers);
        vulkanDrivers = join (guest: guest.mesa.vulkanDrivers);
        galliumVa = lib.any (guest: guest.mesa.galliumVa) guests;
      };
      drivers = join (guest: guest.drivers ++ map (driver: driver.package) guest.levelZeroDrivers);
      programs = join (guest: guest.programs);
      vulkanIcds = join (guest: guest.vulkanIcds);
      blenders = lib.mapAttrs (_: vendor: vendor.guest.blender) vendors;
      levelZeroDrivers = join (
        guest: map (driver: "${driver.package}/${driver.library}") guest.levelZeroDrivers
      );
      media.packages = join (guest: guest.media.packages);
      environment = joinEnvironments (map (guest: guest.environment) guests);
      copyingEnvironment = joinEnvironments (map (guest: guest.copyingEnvironment) guests);
    };

  vendorsFor =
    pkgs:
    readVendors {
      inherit pkgs;
      directory = ../vendors;
      layers = builtins.fromTOML (builtins.readFile ../../layers.toml);
    };
  vendors = vendorsFor pkgs;

  readFixture =
    layers:
    readVendors {
      inherit pkgs;
      directory = ../fixtures/vendors;
      inherit layers;
    };
  fixture = readFixture {
    vendors = {
      first = [ ];
      second = [ ];
    };
  };
  fixtureWithoutSecond = readFixture { vendors.first = [ ]; };
  fixtureGuest = joinGuests fixture;
  names = map (package: package.name);
in
joinPackages vendors
// {
  lib.vendors = vendors;
  lib.vendorsGuest = joinGuests vendors;
  lib.vendorsGuestFor = pkgs: joinGuests (vendorsFor pkgs);

  checks.vendors =
    assert lib.assertMsg (
      fixtureGuest
      // {
        drivers = names fixtureGuest.drivers;
        programs = names fixtureGuest.programs;
        blenders = lib.mapAttrs (_: package: package.name) fixtureGuest.blenders;
        media.packages = names fixtureGuest.media.packages;
      } == {
        kernelModules = [
          "first"
          "second"
        ];
        mesa = {
          galliumDrivers = [
            "first-gallium"
            "second-gallium"
          ];
          vulkanDrivers = [
            "first-vulkan"
            "second-vulkan"
          ];
          galliumVa = true;
        };
        drivers = [
          "first-runtime"
          "first-level-zero"
          "second-runtime"
          "second-level-zero"
        ];
        programs = [
          "first-tool"
          "second-tool"
        ];
        vulkanIcds = [
          "first_icd.json"
          "second_icd.json"
        ];
        blenders = {
          first = "first-blender";
          second = "second-blender";
        };
        levelZeroDrivers = [
          "${pkgs.writeText "first-level-zero" ""}/lib/first-level-zero.so"
          "${pkgs.writeText "second-level-zero" ""}/lib/second-level-zero.so"
        ];
        media.packages = [
          "first-media"
          "second-media"
        ];
        environment = {
          SHARED = "same";
          FIRST = "first";
          SECOND = "second";
        };
        copyingEnvironment = {
          SHARED = "same";
          FIRST = "first";
          SECOND = "second";
        };
      }
    ) "nix/areas/vendors.nix: the guest of the fixture vendors does not join both";
    assert lib.assertMsg (
      !(joinGuests { inherit (fixture) first; }).mesa.galliumVa
    ) "nix/areas/vendors.nix: galliumVa was enabled when no fixture vendor asked for it";
    assert lib.assertMsg (
      lib.mapAttrs (_: package: package.name) (joinPackages fixture) == {
        first-program = "first-program";
        second-program = "second-program";
      }
    ) "nix/areas/vendors.nix: the packages of the fixture vendors do not join both";
    assert lib.assertMsg (
      !(builtins.tryEval (
        lib.attrNames (joinPackages {
          first.packages.tool = pkgs.writeText "first-tool" "";
          second.packages.tool = pkgs.writeText "second-tool" "";
        })
      )).success
    ) "nix/areas/vendors.nix: two packages of one name were joined";
    assert lib.assertMsg (
      !(builtins.tryEval
        (joinEnvironments [
          { SHARED = "first"; }
          { SHARED = "second"; }
        ]).SHARED
      ).success
    ) "nix/areas/vendors.nix: two values of one variable were joined";
    assert lib.assertMsg (
      !(builtins.tryEval (lib.attrNames fixtureWithoutSecond)).success
    ) "nix/areas/vendors.nix: a fixture vendor that the layers do not list was read";
    assert lib.assertMsg (
      !(builtins.tryEval (evalVendor pkgs ../fixtures/misspelled-vendor.nix).guest).success
    ) "nix/areas/vendors.nix: a vendor that sets an option that does not exist was read";
    pkgs.runCommand "ftlproxy-vendors" { } ''touch "$out"'';
}
