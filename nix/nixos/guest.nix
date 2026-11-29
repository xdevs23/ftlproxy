# SPDX-License-Identifier: GPL-3.0-only

{ guestModule, vendorsGuestFor }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.hardware.ftlproxy;
in
{
  options.hardware.ftlproxy = {
    enable = lib.mkEnableOption "the ftlproxy guest module, which udev loads for the transport device for a GPU that ftlproxy forwards";
    vendorDrivers.enable = lib.mkEnableOption "hardware.graphics with the userspace drivers for every GPU vendor that ftlproxy forwards, built from the packages of the guest as ftlproxy builds and tests them";
  };

  config = lib.mkMerge [
    (lib.mkIf cfg.enable {
      boot.extraModulePackages = [ (config.boot.kernelPackages.callPackage guestModule { }) ];
    })
    (lib.mkIf cfg.vendorDrivers.enable {
      hardware.graphics = {
        enable = true;
        extraPackages = (vendorsGuestFor pkgs).drivers;
      };
    })
  ];
}
