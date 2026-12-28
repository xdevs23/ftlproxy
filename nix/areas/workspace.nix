# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  cargo,
  ftlproxy,
  ...
}:
let
  cargoCheck =
    args:
    cargo.vendoredCheck (
      args
      // {
        nativeBuildInputs = [
          pkgs.rustc
          pkgs.clippy
        ]
        ++ args.nativeBuildInputs or [ ];
        env = {
          FTLPROXY_UAPI_SRC = "${ftlproxy.uapi-src}";
        }
        // args.env or { };
      }
    );

  workspace = cargo.project "." [
    "Cargo.toml"
    "Cargo.lock"
    "crates"
  ];
  workspaceEnv = lib.mergeAttrsList (lib.attrValues ftlproxy.lib.crateEnv);
  layer-check = cargo.project "tools/layer-check" [ "tools/layer-check" ];
  silencing-attributes = cargo.project "tools/silencing-attributes" [ "tools/silencing-attributes" ];
  inherit (ftlproxy.lib.cargoProjects)
    uapi-gen
    lock-closure
    registrations-gen
    sys-lint-clean
    render-support
    orbit-yard
    solari-probe
    ;
  layerCheck = cargo.buildRustPackage layer-check { };
  layerFile = builtins.fromTOML (builtins.readFile ../../layers.toml);
  silencingAttributes = cargo.buildRustPackage silencing-attributes { };
  clippyConfig = [ "clippy.toml" ];
  clippyChecks =
    lib.mapAttrs'
      (
        name: project:
        let
          checkName = "${name}-clippy";
        in
        lib.nameValuePair checkName (cargoCheck {
          name = checkName;
          inherit project;
          extraPaths = clippyConfig;
          script = "cargo clippy --all-targets -- -D warnings";
        })
      )
      {
        inherit
          layer-check
          lock-closure
          registrations-gen
          silencing-attributes
          sys-lint-clean
          orbit-yard
          solari-probe
          ;
      };
  clippyAndTestChecks =
    lib.mapAttrs
      (
        name: args:
        cargoCheck (
          {
            inherit name;
            extraPaths = clippyConfig;
            script = ''
              cargo clippy --all-targets -- -D warnings
              cargo test
            '';
          }
          // args
        )
      )
      {
        uapi-gen = {
          project = uapi-gen;
          nativeBuildInputs = [ pkgs.rustPlatform.bindgenHook ];
        };
        render-support = {
          project = render-support;
        };
      };
  projectChecks = clippyChecks // clippyAndTestChecks;
  realNodeTests = [
    "rebound_node"
    "shared_node"
  ];
  realNodeTestsBuilt =
    (cargoCheck {
      name = "real-node-tests";
      project = workspace;
      env = workspaceEnv;
      nativeBuildInputs = [ pkgs.jq ];
      script = ''
        cargo test -p ftlproxy-exec-tests ${
          lib.concatMapStringsSep " " (test: "--test ${test}") realNodeTests
        } --no-run --message-format=json \
          | jq -r 'select(.target.kind == ["test"] and .executable != null)
            | "\(.target.name) \(.executable)"' \
          > executables
      '';
    }).overrideAttrs
      {
        installPhase = ''
          while read -r name executable; do
            install -D "$executable" "$out/bin/$name"
          done < executables
        '';
      };
  kernelRust = [
    "module"
    "tests"
  ];
  rustSource = source.only "ftlproxy-rust-source" (
    lib.concatMap (project: project.paths) (lib.attrValues ftlproxy.lib.cargoProjects) ++ kernelRust
  );
in
{
  lib.cargoProjects = { inherit workspace layer-check silencing-attributes; };

  checks = projectChecks // {
    cargo-test = cargoCheck {
      name = "cargo-test";
      project = workspace;
      env = workspaceEnv;
      script = "cargo test --workspace";
    };

    clippy = cargoCheck {
      name = "clippy";
      project = workspace;
      extraPaths = clippyConfig;
      env = workspaceEnv;
      # --all-targets leaves out the tests with `test = false` (the cargo-check page of the Cargo
      # Book, checked on 2026-11-24).
      script = ''
        cargo clippy --workspace --all-targets -- -D warnings
        cargo clippy -p ftlproxy-harness --test nixos_failures -- -D warnings
        cargo clippy -p ftlproxy-harness --test emulated_sharing -- -D warnings
        cargo clippy -p ftlproxy-harness --test nvidia_files -- -D warnings
        cargo clippy -p ftlproxy-harness --test spike -- -D warnings
        cargo clippy -p ftlproxy-exec-tests --test rebound_node --test shared_node -- -D warnings
      '';
    };

    exec-local-rebound = pkgs.testers.runNixOSTest {
      name = "ftlproxy-exec-local-rebound";
      nodes.machine.boot.kernelModules = [
        "vgem"
        "vkms"
      ];
      testScript = ''
        machine.wait_for_unit("multi-user.target")
      ''
      + lib.concatMapStrings (test: ''
        print(machine.succeed("${realNodeTestsBuilt}/bin/${test}"))
      '') realNodeTests;
    };

    nixos-failures =
      (cargoCheck {
        name = "nixos-failures";
        project = workspace;
        env = workspaceEnv // {
          FTLPROXY_GUESTS = "${ftlproxy.host-guests-nixos-failures}";
        };
        script = "cargo test -p ftlproxy-harness --test nixos_failures";
      }).overrideAttrs
        { requiredSystemFeatures = [ "kvm" ]; };

    emulated-sharing =
      (cargoCheck {
        name = "emulated-sharing";
        project = workspace;
        extraPaths = [
          "tests/plans/sharing.toml"
          "tests/snapshots/small-vram.json"
        ];
        env = workspaceEnv // {
          FTLPROXY_GUESTS = "${ftlproxy.host-guests-sharing}";
          FTLPROXY_TEST_RELAY = lib.getExe' ftlproxy.ftlproxy-test-relay "ftlproxy-test-relay";
          FTLPROXY_PROBE = lib.getExe' ftlproxy.ftlproxy-probe "ftlproxy-probe";
        };
        script = "cargo test -p ftlproxy-harness --test emulated_sharing";
      }).overrideAttrs
        { requiredSystemFeatures = [ "kvm" ]; };

    nvidia-files =
      (cargoCheck {
        name = "nvidia-files";
        project = workspace;
        extraPaths = [
          "tests/plans/nvidia-files.toml"
          "tests/snapshots/nvidia.json"
        ];
        env = workspaceEnv // {
          FTLPROXY_GUESTS = "${ftlproxy.host-guests-sharing}";
          FTLPROXY_TEST_RELAY = lib.getExe' ftlproxy.ftlproxy-test-relay "ftlproxy-test-relay";
          FTLPROXY_PROBE = lib.getExe' ftlproxy.ftlproxy-probe "ftlproxy-probe";
        };
        script = "cargo test -p ftlproxy-harness --test nvidia_files";
      }).overrideAttrs
        { requiredSystemFeatures = [ "kvm" ]; };

    spike =
      (cargoCheck {
        name = "spike";
        project = workspace;
        extraPaths = [ "tests/plans/spike.toml" ];
        env = workspaceEnv // {
          FTLPROXY_GUESTS = "${ftlproxy.host-guests-spike}";
        };
        script = "cargo test -p ftlproxy-harness --test spike";
      }).overrideAttrs
        { requiredSystemFeatures = [ "kvm" ]; };

    plans = cargoCheck {
      name = "plans";
      project = workspace;
      extraPaths = clippyConfig ++ [ "tests/plans" ];
      script = ''
        cargo clippy -p ftlproxy-plan --test plans -- -D warnings
        cargo clippy -p ftlproxy-plan-tests --test opengl -- -D warnings
        cargo test -p ftlproxy-plan --test plans
        cargo test -p ftlproxy-plan-tests --test opengl
      '';
    };

    snapshots = cargoCheck {
      name = "snapshots";
      project = workspace;
      extraPaths = [ "tests/snapshots" ];
      script = ''
        written=$(mktemp)
        cargo run -p ftlproxy-vendors-tests --example small_vram_snapshot -- "$written"
        diff -u tests/snapshots/small-vram.json "$written"
        cargo run -p ftlproxy-vendors-tests --example nvidia_snapshot -- "$written"
        diff -u tests/snapshots/nvidia.json "$written"
      '';
    };

    rustfmt =
      pkgs.runCommand "ftlproxy-rustfmt"
        {
          src = rustSource;
          nativeBuildInputs = [ pkgs.rustfmt ];
        }
        ''
          cd "$src"
          find crates tools games -name '*.rs' -exec rustfmt --check --edition 2024 {} +
          find module tests -name '*.rs' -exec rustfmt --check --edition 2021 {} +
          touch "$out"
        '';

    silencing-attributes =
      pkgs.runCommand "ftlproxy-silencing-attributes"
        {
          src = rustSource;
          nativeBuildInputs = [ silencingAttributes ];
        }
        ''
          cd "$src"
          ftlproxy-silencing-attributes .
          touch "$out"
        '';

    nixfmt =
      pkgs.runCommand "ftlproxy-nixfmt"
        {
          src = source.only "ftlproxy-nix-source" [
            "flake.nix"
            "nix"
          ];
          nativeBuildInputs = [ pkgs.nixfmt ];
        }
        ''
          cd "$src"
          find . -name '*.nix' -exec nixfmt --check {} +
          touch "$out"
        '';

    layers =
      pkgs.runCommand "ftlproxy-layers"
        {
          src = source.only "ftlproxy-layers-source" (
            [
              "Cargo.toml"
              "crates"
              "layers.toml"
            ]
            ++ layerFile.sources_without_vendor.directories
          );
          nativeBuildInputs = [
            pkgs.cargo
            layerCheck
          ];
        }
        ''
          cd "$src"
          ftlproxy-layer-check
          touch "$out"
        '';

    ruff =
      pkgs.runCommand "ftlproxy-ruff"
        {
          src = source.only "ftlproxy-python-source" [
            "ruff.toml"
            "tests"
          ];
          nativeBuildInputs = [ pkgs.ruff ];
        }
        ''
          cd "$src"
          ruff format --check --no-cache
          ruff check --no-cache
          touch "$out"
        '';
  };
}
