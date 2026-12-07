# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  buildPlatforms,
  ftlproxy,
  ...
}:
let
  inherit (ftlproxy.lib.cargoProjects) workspace;

  workspaceBinaryWith =
    rustPlatform: name:
    rustPlatform.buildRustPackage {
      pname = name;
      version = "0.1.0";
      src = source.only "ftlproxy-${name}-source" workspace.paths;
      cargoLock.lockFile = workspace.lockFile;
      cargoBuildFlags = [
        "--package"
        name
      ];
      env = {
        FTLPROXY_UAPI_SRC = "${ftlproxy.uapi-src}";
      }
      // crateEnv.${name} or { };
      doCheck = false;
      meta.mainProgram = name;
    };
  workspaceBinary = workspaceBinaryWith pkgs.rustPlatform;
  staticWorkspaceBinary = workspaceBinaryWith buildPlatforms.staticMusl.rustPlatform;

  loaderBinary =
    name: package:
    (workspaceBinary name).overrideAttrs (old: {
      postFixup = (old.postFixup or "") + ''
        patchelf --add-rpath ${lib.getLib package}/lib "$out/bin/${name}"
      '';
    });

  gltest-shaders =
    pkgs.runCommand "ftlproxy-gltest-shaders"
      {
        src = source.only "ftlproxy-gltest-shaders" [ "crates/ftlproxy-gltest/shaders" ];
        nativeBuildInputs = [ pkgs.glslang ];
      }
      ''
        cd "$src/crates/ftlproxy-gltest/shaders"
        for fragment in *.frag; do
          glslangValidator -l scene.vert "$fragment"
        done
        touch "$out"
      '';

  crateEnv =
    let
      glslang.FTLPROXY_GLSLANG = lib.getExe' pkgs.glslang "glslangValidator";
    in
    rec {
      ftlproxy-vkcompute = glslang;
      ftlproxy-vkdraw = glslang;
      ftlproxy-vkray = glslang;
      ftlproxy-levelzero.FTLPROXY_LEVELZERO_SRC = "${ftlproxy.levelzero-src}";
      ftlproxy-zecompute = ftlproxy-levelzero // {
        FTLPROXY_OPENCL_CLANG = lib.getExe' pkgs.llvmPackages.clang-unwrapped "clang";
      };
      ftlproxy-media.FTLPROXY_MEDIA_FIXTURES = "${ftlproxy.media-fixtures}";
    };

  harness = workspaceBinary "ftlproxy-harness";

  wrapWithPrograms =
    {
      name,
      package,
      program,
      programs,
      arguments ? [ ],
    }:
    let
      setPrograms = lib.mapAttrsToList (variable: path: "--set ${variable} ${path}") programs;
    in
    pkgs.runCommand name
      {
        nativeBuildInputs = [ pkgs.makeWrapper ];
        meta.mainProgram = program;
      }
      ''
        makeWrapper ${lib.getExe' package program} "$out/bin/${program}" \
          ${lib.escapeShellArgs arguments} ${toString setPrograms}
      '';

  wrappedHarness =
    name: manifestArguments:
    wrapWithPrograms {
      inherit name;
      package = harness;
      program = "ftlproxy-harness";
      arguments = manifestArguments;
      programs = {
        FTLPROXY_TEST_RELAY = lib.getExe' ftlproxy.ftlproxy-test-relay "ftlproxy-test-relay";
        FTLPROXY_PROBE = lib.getExe' ftlproxy.ftlproxy-probe "ftlproxy-probe";
      };
    };

in
{
  ftlproxy-plan = workspaceBinary "ftlproxy-plan";
  ftlproxy-probe = workspaceBinary "ftlproxy-probe";
  ftlproxy-desktop = workspaceBinary "ftlproxy-desktop";
  ftlproxy-relay = workspaceBinary "ftlproxy-relay";
  ftlproxy-test-relay = workspaceBinary "ftlproxy-test-relay";
  ftlproxy-relay-launcher = wrapWithPrograms {
    name = "ftlproxy-relay-launcher";
    package = workspaceBinary "ftlproxy-relay-launcher";
    program = "ftlproxy-relay-launcher";
    programs.FTLPROXY_RELAY = lib.getExe' ftlproxy.ftlproxy-relay "ftlproxy-relay";
  };
  ftlproxy-hostd = workspaceBinary "ftlproxy-hostd";

  ftlproxy-init = staticWorkspaceBinary "ftlproxy-init";

  ftlproxy-vklist = loaderBinary "ftlproxy-vklist" pkgs.vulkan-loader;
  ftlproxy-vkcompute = loaderBinary "ftlproxy-vkcompute" pkgs.vulkan-loader;
  ftlproxy-vkdraw = loaderBinary "ftlproxy-vkdraw" pkgs.vulkan-loader;
  ftlproxy-vkray = loaderBinary "ftlproxy-vkray" pkgs.vulkan-loader;
  ftlproxy-clcompute = loaderBinary "ftlproxy-clcompute" pkgs.ocl-icd;
  ftlproxy-zecompute = loaderBinary "ftlproxy-zecompute" pkgs.level-zero;
  ftlproxy-gltest = loaderBinary "ftlproxy-gltest" pkgs.libglvnd;
  ftlproxy-media = loaderBinary "ftlproxy-media" pkgs.libva;
  lib = {
    inherit
      crateEnv
      wrappedHarness
      workspaceBinary
      staticWorkspaceBinary
      ;
    transportDeviceConfig =
      socket:
      pkgs.runCommand "ftlproxy-transport-device.conf" { } ''
        ${lib.getExe' (workspaceBinary "ftlproxy-relay-launcher") "ftlproxy-relay-launcher"} \
          socket-config --socket ${lib.escapeShellArg socket} > "$out"
      '';
  };
  checks = { inherit gltest-shaders; };

  ftlproxy-harness = wrappedHarness "ftlproxy-harness" [
    "--set-default"
    "FTLPROXY_GUESTS"
    "${ftlproxy.guests}"
  ];
}
