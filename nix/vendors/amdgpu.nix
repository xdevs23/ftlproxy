# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  ...
}:
{
  packages = { };

  uapi = {
    header = "drm/amdgpu_drm.h";
    ioctlPrefix = "DRM_IOCTL_AMDGPU_";
  };

  guest = {
    kernelModules = [ "amdgpu" ];
    mesa = {
      galliumDrivers = [ "radeonsi" ];
      vulkanDrivers = [ "amd" ];
      galliumVa = true;
    };
    drivers = [ ];
    programs = [ ];
    vulkanIcds = [ "radeon_icd.x86_64.json" ];
    blender = pkgs.pkgsRocm.blender;
    levelZeroDrivers = [ ];
    media.packages = [ ];
    copyingEnvironment = { };
  };
}
