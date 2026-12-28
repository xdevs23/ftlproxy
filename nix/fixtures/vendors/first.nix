# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
{
  packages.first-program = pkgs.writeText "first-program" "";

  uapi = {
    header = "drm/first_drm.h";
    ioctlPrefix = "DRM_IOCTL_FIRST_";
  };

  guest = {
    kernelModules = [ "first" ];
    mesa = {
      galliumDrivers = [ "first-gallium" ];
      vulkanDrivers = [ "first-vulkan" ];
      galliumVa = false;
    };
    drivers = [ (pkgs.writeText "first-runtime" "") ];
    programs = [ (pkgs.writeText "first-tool" "") ];
    vulkanIcds = [ "first_icd.json" ];
    blender = pkgs.writeText "first-blender" "";
    levelZeroDrivers = [
      {
        package = pkgs.writeText "first-level-zero" "";
        library = "lib/first-level-zero.so";
      }
    ];
    media.packages = [ (pkgs.writeText "first-media" "") ];
    environment = {
      SHARED = "same";
      FIRST = "first";
    };
    copyingEnvironment = {
      SHARED = "same";
      FIRST = "first";
    };
  };
}
