# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  ...
}:
{
  packages = { };

  uapi = {
    header = "drm/nouveau_drm.h";
    ioctlPrefix = "DRM_IOCTL_NOUVEAU_";
  };

  guest = {
    kernelModules = [ "nouveau" ];
    mesa = {
      galliumDrivers = [ ];
      vulkanDrivers = [ "nouveau" ];
      galliumVa = false;
    };
    drivers = [ ];
    programs = [ ];
    vulkanIcds = [ "nouveau_icd.x86_64.json" ];
    blender = pkgs.blender;
    levelZeroDrivers = [ ];
    media.packages = [ ];
    # Before Turing the loader picks the nouveau Gallium driver, which the guest does not carry,
    # unless NOUVEAU_USE_ZINK is set (nouveau_zink_predicate in src/loader/loader.c of Mesa 26.3.1,
    # checked on 2026-12-18).
    environment.NOUVEAU_USE_ZINK = "1";
    copyingEnvironment = { };
  };
}
