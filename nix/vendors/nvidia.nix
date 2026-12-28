# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  ftlproxy,
  config,
  ...
}:
let
  driver = pkgs.fetchFromGitHub {
    owner = "NVIDIA";
    repo = "open-gpu-kernel-modules";
    rev = "595.112.07";
    hash = "sha256-nQnXGCcvo4i7eGaVft3Xc9dRUPPH0v9Zi87cfI4i/Ys=";
  };
in
{
  packages = {
    ftlproxy-nvidia-files = ftlproxy.lib.workspaceBinary "ftlproxy-nvidia-files";
  };

  uapi = {
    header = "nv_drm_common_ioctl.h";
    ioctlPrefix = "DRM_IOCTL_NVIDIA_";
    include = [ "${driver}/kernel-open/nvidia-drm" ];
    # The header defines its commands only for Linux and the BSDs, and takes the fixed-width integer
    # types of C99 for granted (kernel-open/nvidia-drm/nv_drm_common_ioctl.h of nvidia-open
    # 595.112.07, checked on 2026-12-18).
    defines = [
      "NV_LINUX"
      "int32_t=__s32"
      "uint8_t=__u8"
      "uint16_t=__u16"
      "uint32_t=__u32"
      "uint64_t=__u64"
    ];
    layouts = [
      {
        root = "${driver}";
        selection = "nix/vendors/nvidia/rm.toml";
      }
    ];
  };

  guest = {
    kernelModules = [ ];
    mesa = {
      galliumDrivers = [ ];
      vulkanDrivers = [ ];
      galliumVa = false;
    };
    drivers = [ ];
    programs = [ config.packages.ftlproxy-nvidia-files ];
    vulkanIcds = [ ];
    blender = pkgs.blender;
    levelZeroDrivers = [ ];
    media.packages = [ ];
    environment = { };
    copyingEnvironment = { };
  };
}
