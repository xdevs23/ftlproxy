# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  cargo,
  ftlproxy,
  ...
}:
let
  writeLockFile = "cargo metadata --format-version 1 > /dev/null";

  lockCheck =
    checkName: project:
    cargo.vendoredCheck {
      name = checkName;
      inherit project;
      nativeBuildInputs = [ pkgs.diffutils ];
      script = ''
        committed="$NIX_BUILD_TOP/Cargo.lock.committed"
        cp Cargo.lock "$committed"
        ${writeLockFile}
        if ! diff --unified "$committed" Cargo.lock; then
          echo ${lib.escapeShellArg "${project.dir}/Cargo.lock differs from the lock file that cargo writes, as the diff above shows. Run `${writeLockFile}` in ${project.dir} and commit the lock file that it writes."} >&2
          exit 1
        fi
      '';
    };
in
{
  checks = lib.mapAttrs' (
    name: project:
    let
      checkName = "lock-${name}";
    in
    lib.nameValuePair checkName (lockCheck checkName project)
  ) ftlproxy.lib.cargoProjects;
}
