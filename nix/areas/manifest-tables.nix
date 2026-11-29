# SPDX-License-Identifier: GPL-3.0-only

{
  lib,
  cargo,
  ftlproxy,
  ...
}:
let
  sharedTables =
    project:
    let
      inherit (cargo.manifest project) workspace;
    in
    {
      inherit (workspace) package lints;
    };
  reference = ftlproxy.lib.cargoProjects.workspace;
  others = lib.removeAttrs ftlproxy.lib.cargoProjects [ "workspace" ];
  differing = lib.filter (project: sharedTables project != sharedTables reference) (
    lib.attrValues others
  );
in
{
  checks.manifest-tables-agree = ftlproxy.lib.checkFailingWith "manifest-tables-agree" (
    if differing == [ ] then
      null
    else
      "nix/areas/manifest-tables.nix: the [workspace.package] or [workspace.lints] tables of ${
        lib.concatMapStringsSep ", " (project: "${project.dir}/Cargo.toml") differing
      } differ from those of Cargo.toml at the root. Give these manifests the two tables of the root."
  );
}
