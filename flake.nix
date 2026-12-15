# SPDX-License-Identifier: GPL-3.0-only

{
  description = "Forwarding of host GPUs into virtual machines, for each DRM driver with a vendor crate";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      ftlproxy = import ./nix {
        inherit nixpkgs system;
        root = ./.;
        sourceDate = self.lastModified;
      };
    in
    {
      legacyPackages.${system} = ftlproxy;
      devShells.${system}.default = ftlproxy.shell;
      checks.${system} = ftlproxy.checks;
      inherit (ftlproxy) nixosModules;
      apps.${system} =
        nixpkgs.lib.genAttrs
          (
            [
              "update-advisory-db"
              "check-yanked-versions"
              "ftlproxy-relay-launcher"
              "ftlproxy-hostd"
              "gpu-check"
              "ultra-vm-display-test"
            ]
            ++ ftlproxy.lib.hostHarnessNames
          )
          (name: {
            type = "app";
            program = nixpkgs.lib.getExe ftlproxy.${name};
          });
    };
}
