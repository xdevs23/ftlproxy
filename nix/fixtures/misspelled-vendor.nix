# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
{
  packages = { };

  uapi = {
    header = "drm/misspelled_drm.h";
    ioctlPrefix = "DRM_IOCTL_MISSPELLED_";
  };

  guest = {
    kernelModules = [ "misspelled" ];
    mesa = {
      galliumDrivers = [ ];
      vulkanDrivers = [ ];
      galliumVa = false;
    };
    drivers = [ (pkgs.writeText "misspelled-runtime" "") ];
    programs = [ ];
    vulkanIcd = [ "misspelled_icd.json" ];
    blender = pkgs.writeText "blender" "";
    levelZeroDrivers = [ ];
    media.packages = [ ];
    copyingEnvironment = { };
  };
}
