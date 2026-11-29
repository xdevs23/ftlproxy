# SPDX-License-Identifier: GPL-3.0-only

{ lib }:
let
  isWorkspaceCrate = lib.hasPrefix "ftlproxy-";

  manifest = name: builtins.fromTOML (builtins.readFile (../crates + "/${name}/Cargo.toml"));

  dependencyTable = name: (manifest name).dependencies or { };

  dependencyAndBuildTables = name: dependencyTable name // (manifest name).build-dependencies or { };

  dependencies =
    name:
    lib.attrNames (
      lib.filterAttrs (_name: spec: !(lib.isAttrs spec && spec.optional or false)) (dependencyTable name)
    );

  closureThrough =
    dependenciesOf: roots:
    let
      inOrder =
        name:
        lib.unique (lib.concatMap inOrder (lib.filter isWorkspaceCrate (dependenciesOf name)) ++ [ name ]);
    in
    lib.unique (lib.concatMap inOrder roots);

  closureWithFeatures = closureThrough (name: lib.attrNames (dependencyAndBuildTables name));
in
{
  inherit dependencies isWorkspaceCrate;

  license = name: (manifest name).package.license;

  closure = closureThrough dependencies;

  sources = roots: [ "Cargo.toml" ] ++ map (name: "crates/${name}") (closureWithFeatures roots);
}
