# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  ftlproxy,
  config,
  ...
}:
let
  computeRuntime = pkgs.callPackage ./xe/compute-runtime.nix {
    level-zero-raytracing-support = pkgs.callPackage ./xe/level-zero-raytracing-support.nix { };
  };
in
{
  packages = {
    ftlproxy-xe-memtest = ftlproxy.lib.workspaceBinary "ftlproxy-xe-memtest";
    ftlproxy-xe-self-test = ftlproxy.lib.workspaceBinary "ftlproxy-xe-self-test";
    ftlproxy-xe-self-test-static = ftlproxy.lib.staticWorkspaceBinary "ftlproxy-xe-self-test";
  };

  uapi = {
    header = "drm/xe_drm.h";
    ioctlPrefix = "DRM_IOCTL_XE_";
  };

  guest = {
    kernelModules = [ "xe" ];
    mesa = {
      galliumDrivers = [ "iris" ];
      vulkanDrivers = [ "intel" ];
      galliumVa = false;
    };
    drivers = [ ];
    programs = [ config.packages.ftlproxy-xe-memtest ];
    vulkanIcds = [ "intel_icd.x86_64.json" ];
    blender = pkgs.blender-oneapi;
    levelZeroDrivers = [
      {
        package = computeRuntime;
        library = "lib/libze_intel_gpu.so.1";
      }
    ];
    media.packages = [ pkgs.intel-media-driver ];
    copyingEnvironment = {
      NEOReadDebugKeys = "1";
      EnableDirectSubmission = "0";
      EnableHostPointerImport = "0";
    };
  };
}
