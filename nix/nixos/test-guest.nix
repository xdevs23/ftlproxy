# SPDX-License-Identifier: GPL-3.0-only

{
  ftlproxy-plan,
  programs,
  vulkanEnvironment,
  shares,
}:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  share =
    { tag, ... }:
    options: {
      device = tag;
      fsType = "9p";
      options = [
        "trans=virtio"
        "version=9p2000.L"
      ]
      ++ options;
    };
  endRun = {
    ExecStart = [
      ""
      (lib.getExe' ftlproxy-plan "ftlproxy-boot-record")
    ];
    ExecStopPost = "${lib.getExe' config.systemd.package "systemctl"} --no-block poweroff";
    StandardError = "tty";
  };
in
{
  hardware.ftlproxy.vendorDrivers.enable = true;

  boot.loader.grub.enable = false;
  boot.kernelParams = [ "boot.panic_on_fail" ];
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
  ];
  boot.initrd.kernelModules = [ "9pnet_virtio" ];
  boot.consoleLogLevel = 7;
  fileSystems = {
    "/" = {
      device = "none";
      fsType = "tmpfs";
      options = [ "mode=0755" ];
    };
    "/nix/store" = {
      device = shares.store_disk;
      fsType = "erofs";
      options = [ "ro" ];
    };
    ${shares.input.mount_point} = share shares.input [ "ro" ];
    ${shares.output.mount_point} = share shares.output [ ];
  };

  networking.useDHCP = false;
  nix.enable = false;
  documentation.enable = false;
  system.stateVersion = lib.trivial.release;

  systemd.services = {
    ftlproxy-plan = {
      wantedBy = [ "multi-user.target" ];
      path = programs ++ [
        pkgs.bash
        pkgs.util-linux
      ];
      environment = vulkanEnvironment // {
        XDG_RUNTIME_DIR = "/run/user/0";
      };
      serviceConfig = {
        Type = "oneshot";
        ExecStart = lib.getExe' ftlproxy-plan "ftlproxy-plan";
        StandardError = "journal+console";
        RuntimeDirectory = "user/0";
        RuntimeDirectoryMode = "0700";
      };
    };
    ftlproxy-end-run = {
      wantedBy = [ "multi-user.target" ];
      after = [ "ftlproxy-plan.service" ];
      before = [ "shutdown.target" ];
      conflicts = [ "shutdown.target" ];
      unitConfig.DefaultDependencies = false;
      serviceConfig = endRun // {
        Type = "oneshot";
      };
    };
  }
  // lib.genAttrs [ "emergency" "rescue" ] (_: {
    serviceConfig = endRun // {
      StandardInput = "null";
    };
  });
}
