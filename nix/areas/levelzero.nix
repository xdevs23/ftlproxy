# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  ftlproxy,
  ...
}:
let
  selection = "crates/ftlproxy-levelzero/bindings.toml";

  levelzeroArguments = lib.escapeShellArgs [
    "levelzero"
    "${pkgs.level-zero}/include"
    selection
  ];
in
{
  levelzero-src =
    pkgs.runCommand "ftlproxy-levelzero-src-${pkgs.level-zero.version}"
      {
        src = source.only "ftlproxy-levelzero-selection" [ selection ];
        nativeBuildInputs = [
          ftlproxy.lib.uapiGenerator.package
          pkgs.rustPlatform.bindgenHook
        ];
        passthru = {
          generatorArguments = levelzeroArguments;
          repositoryInputs = [ selection ];
        };
      }
      ''
        cd "$src"
        ftlproxy-uapi-gen "$out" ${levelzeroArguments}
      '';
}
