# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  crates,
  cargo,
  ftlproxy,
  ...
}:
let
  workspaceCratesOf =
    dir:
    lib.attrNames (
      lib.filterAttrs (_name: spec: lib.hasPrefix "../../crates/" (spec.path or ""))
        (builtins.fromTOML (builtins.readFile (../.. + "/${dir}/Cargo.toml"))).workspace.dependencies
    );

  cargoProjects = rec {
    render-support = cargo.project "games/render-support" (
      [ "games/render-support" ] ++ crates.sources (workspaceCratesOf "games/render-support")
    );
    orbit-yard = cargo.project "games/orbit-yard" (render-support.paths ++ [ "games/orbit-yard" ]);
    solari-probe = cargo.project "games/solari-probe" (
      lib.unique (
        render-support.paths
        ++ [
          "games/solari-probe"
          "tests/plans/solari.toml"
        ]
        ++ crates.sources [ "ftlproxy-plan" ]
      )
    );
  };

  orbitYardLibraries = [
    pkgs.vulkan-loader
    pkgs.libglvnd
    pkgs.libx11
    pkgs.libxcursor
    pkgs.libxi
    pkgs.libxcb
    pkgs.libxkbcommon
  ];
in
{
  lib = { inherit cargoProjects; };

  ftlproxy-orbit-yard = cargo.buildRustPackage cargoProjects.orbit-yard {
    postFixup = ''
      patchelf --add-rpath ${lib.makeLibraryPath orbitYardLibraries} "$out/bin/ftlproxy-orbit-yard"
    '';
  };

  ftlproxy-solari-probe = cargo.buildRustPackage cargoProjects.solari-probe {
    env.FTLPROXY_UAPI_SRC = "${ftlproxy.uapi-src}";
    postFixup = ''
      patchelf --add-rpath ${lib.makeLibraryPath [ pkgs.vulkan-loader ]} "$out/bin/ftlproxy-solari-probe"
    '';
  };
}
