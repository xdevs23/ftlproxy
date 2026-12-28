# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
{
  packages.second-program = pkgs.writeText "second-program" "";

  uapi = {
    header = "drm/second_drm.h";
    ioctlPrefix = "DRM_IOCTL_SECOND_";
  };

  guest = {
    kernelModules = [ "second" ];
    mesa = {
      galliumDrivers = [ "second-gallium" ];
      vulkanDrivers = [ "second-vulkan" ];
      galliumVa = true;
    };
    drivers = [ (pkgs.writeText "second-runtime" "") ];
    programs = [ (pkgs.writeText "second-tool" "") ];
    vulkanIcds = [ "second_icd.json" ];
    blender = pkgs.writeText "second-blender" "";
    levelZeroDrivers = [
      {
        package = pkgs.writeText "second-level-zero" "";
        library = "lib/second-level-zero.so";
      }
    ];
    media.packages = [ (pkgs.writeText "second-media" "") ];
    environment = {
      SHARED = "same";
      SECOND = "second";
    };
    copyingEnvironment = {
      SHARED = "same";
      SECOND = "second";
    };
  };
}
