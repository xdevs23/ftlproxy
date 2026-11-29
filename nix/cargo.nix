# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, source }:
let
  manifest = project: builtins.fromTOML (builtins.readFile (../. + "/${project.dir}/Cargo.toml"));

  packageOf =
    project:
    let
      inherit (manifest project) package workspace;
    in
    {
      inherit (package) name;
      version =
        if package.version == { workspace = true; } then workspace.package.version else package.version;
    };
in
{
  inherit manifest;

  project = dir: paths: {
    inherit dir paths;
    lockFile = ../. + "/${dir}/Cargo.lock";
  };

  vendoredCheck =
    {
      name,
      project,
      extraPaths ? [ ],
      nativeBuildInputs ? [ ],
      env ? { },
      script,
    }:
    pkgs.stdenv.mkDerivation {
      name = "ftlproxy-${name}";
      src = source.only "ftlproxy-${name}-source" (project.paths ++ extraPaths);
      cargoDeps = pkgs.rustPlatform.importCargoLock { inherit (project) lockFile; };
      cargoRoot = project.dir;
      nativeBuildInputs = [
        pkgs.rustPlatform.cargoSetupHook
        pkgs.cargo
      ]
      ++ nativeBuildInputs;
      env = {
        CARGO_NET_OFFLINE = "true";
      }
      // env;
      buildPhase = ''
        runHook preBuild
        cd ${project.dir}
        ${script}
        runHook postBuild
      '';
      installPhase = "touch $out";
    };

  buildRustPackage =
    project: args:
    let
      inherit (packageOf project) name version;
    in
    pkgs.rustPlatform.buildRustPackage (
      {
        pname = name;
        inherit version;
        src = source.only "${name}-source" project.paths;
        cargoRoot = project.dir;
        buildAndTestSubdir = project.dir;
        cargoLock.lockFile = project.lockFile;
      }
      // args
    );
}
