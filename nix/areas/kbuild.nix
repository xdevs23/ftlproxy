# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  cargo,
  crates,
  ftlproxy,
  ...
}:
let
  inherit (ftlproxy.lib.cargoProjects.workspace) lockFile;
  toml = pkgs.formats.toml { };
  layers = builtins.fromTOML (builtins.readFile ../../layers.toml);

  inherit (crates) dependencies;
  kbuildName =
    name:
    if name == "zerocopy" then
      "ftlproxy_zerocopy"
    else if crates.isWorkspaceCrate name then
      lib.replaceStrings [ "-" ] [ "_" ] name
    else
      throw "kbuild compiles no crate ${name}";
  kbuildRoots = [
    "ftlproxy-guest"
    "ftlproxy-vendors"
  ];
  kbuildCrates = crates.closure kbuildRoots;

  lockClosureProject = cargo.project "tools/lock-closure" (
    [ "tools/lock-closure" ] ++ crates.sources [ "ftlproxy-causes" ]
  );
  lockClosure = cargo.buildRustPackage lockClosureProject { };

  registrationsGenProject = cargo.project "tools/registrations-gen" (
    [ "tools/registrations-gen" ] ++ crates.sources [ "ftlproxy-build-script" ]
  );
  registrationsGen = cargo.buildRustPackage registrationsGenProject { };
  vendors-registrations =
    pkgs.runCommand "ftlproxy-vendors-registrations"
      {
        src = source.only "ftlproxy-vendors-registrations-source" (crates.sources [ "ftlproxy-vendors" ]);
        nativeBuildInputs = [ registrationsGen ];
      }
      ''
        mkdir "$out"
        ftlproxy-registrations-gen "$src/crates/ftlproxy-vendors" > "$out/registrations.rs"
      '';
  rootDependencies = lib.listToAttrs (
    lib.concatMap (
      root:
      map (
        name:
        lib.nameValuePair name {
          package = root;
          path = [ name ];
        }
      ) (lib.filter (name: !crates.isWorkspaceCrate name) (dependencies root))
    ) kbuildRoots
  );
  kbuildLockRequest = toml.generate "ftlproxy-kbuild-lock-request.toml" {
    lock-file = lockFile;
    dependencies = rootDependencies // {
      zerocopy-derive = rootDependencies.zerocopy // {
        path = rootDependencies.zerocopy.path ++ [ "zerocopy-derive" ];
      };
    };
  };
  kbuildLock = pkgs.runCommand "ftlproxy-kbuild-lock" { nativeBuildInputs = [ lockClosure ]; } ''
    mkdir "$out"
    ftlproxy-lock-closure ${kbuildLockRequest} "$out"
  '';
  vendor = pkgs.rustPlatform.importCargoLock {
    lockFileContents = builtins.readFile "${kbuildLock}/Cargo.lock";
  };
  kbuildVersions = builtins.fromTOML (builtins.readFile "${kbuildLock}/versions.toml");
  zerocopyVersion = kbuildVersions.zerocopy;
  zerocopyDeriveVersion = kbuildVersions.zerocopy-derive;

  rustToolchain =
    kernel:
    lib.filter (
      dependency:
      lib.elem (lib.getName dependency) [
        "rustc"
        "rust-bindgen-unwrapped"
      ]
    ) kernel.moduleBuildDependencies;

  kernelClippy = pkgs.clippy;

  holderManifest = toml.generate "Cargo.toml" {
    package = {
      name = "zerocopy-derive-holder";
      version = "0.0.0";
      edition = "2024";
    };
    dependencies.zerocopy-derive.path = "../zerocopy-derive";
  };
  cargoConfig = toml.generate "config.toml" {
    source.crates-io.replace-with = "vendored";
    source.vendored.directory = "${vendor}";
  };
  # The passthru of a nixpkgs kernel has no cargo (pkgs/os-specific/linux/kernel/build.nix of
  # nixpkgs 26.11, checked on 2026-11-23), so the cargo of the project runs the build.
  zerocopyDerive =
    kernel:
    kernel.stdenv.mkDerivation {
      name = "ftlproxy-zerocopy-derive-${zerocopyDeriveVersion}";
      nativeBuildInputs = rustToolchain kernel ++ [ pkgs.cargo ];
      dontUnpack = true;
      buildPhase = ''
        cp -r --dereference ${vendor}/zerocopy-derive-${zerocopyDeriveVersion} zerocopy-derive
        chmod -R u+w zerocopy-derive
        patch -d zerocopy-derive -p1 < ${../patches/zerocopy-derive-ascii-field-markers.patch}
        mkdir -p holder/src .cargo
        : > holder/src/lib.rs
        cp ${holderManifest} holder/Cargo.toml
        cp ${cargoConfig} .cargo/config.toml
        CARGO_HOME=$PWD/.cargo-home cargo build --release --offline \
          --manifest-path holder/Cargo.toml --package zerocopy-derive
      '';
      installPhase = ''
        install -Dm444 holder/target/release/libzerocopy_derive.so -t "$out"
      '';
    };

  kbuildEnv =
    kernel:
    assert lib.assertMsg kernel.withRust
      "ftlproxy: kernel ${kernel.version} was built without Rust (CONFIG_RUST), and the ftlproxy modules are written in Rust: use a kernel built with CONFIG_RUST=y";
    assert lib.assertMsg (lib.elem pkgs.rustc.unwrapped (rustToolchain kernel))
      "ftlproxy: kernel ${kernel.version} was built with another rustc than ${pkgs.rustc.unwrapped.name}, the rustc that the clippy for the modules is built from: build the modules with the nixpkgs that the kernel was built with";
    {
      KDIR = ftlproxy.lib.kdir kernel;
      FTLPROXY_UAPI_SRC = "${ftlproxy.uapi-src}";
      FTLPROXY_VENDORS_GEN = "${vendors-registrations}";
      FTLPROXY_ZEROCOPY_SRC = "${vendor}/zerocopy-${zerocopyVersion}";
      FTLPROXY_ZEROCOPY_VERSION = zerocopyVersion;
      FTLPROXY_ZEROCOPY_DERIVE = "${zerocopyDerive kernel}";
      FTLPROXY_CRATES = toString (map kbuildName kbuildCrates);
      FTLPROXY_VENDOR_CRATES = toString (
        map kbuildName (lib.concatLists (lib.attrValues layers.vendors))
      );
    }
    // lib.listToAttrs (
      map (
        name:
        lib.nameValuePair "FTLPROXY_DEPS_${kbuildName name}" (toString (map kbuildName (dependencies name)))
      ) kbuildCrates
    );

  describeBuildFailure =
    kernel:
    let
      supported = lib.concatStringsSep ", " (
        lib.mapAttrsToList (
          name: attribute: "Linux ${ftlproxy.kernels.${name}.version} (${attribute})"
        ) ftlproxy.lib.kernelPackagesAttributes
      );
    in
    "ftlproxy: the build of the modules against Linux ${kernel.version} failed. The checks of this flake build them against ${supported} of the nixpkgs that the flake uses: with another kernel, build them against one of those, and with one of those kernels, report the error above as a defect in ftlproxy";

  kbuildModule =
    {
      kernel,
      dir,
      products,
      sources ? [ ],
    }:
    let
      installModDir = "extra";
      makeFlags = kernel.commonMakeFlags ++ [ "CLIPPY=1" ];
    in
    kernel.stdenv.mkDerivation (finalAttrs: {
      name = "ftlproxy-${baseNameOf dir}-${kernel.modDirVersion}";
      src = source.only "ftlproxy-${baseNameOf dir}-source" (
        [
          "kbuild"
          dir
        ]
        ++ map (crate: "crates/${crate}") kbuildCrates
        ++ sources
      );
      nativeBuildInputs = kernel.moduleBuildDependencies ++ [ kernelClippy ];
      env = kbuildEnv kernel // {
        KRUSTFLAGS = "-Dwarnings";
      };
      buildPhase = ''
        runHook preBuild
        make ${lib.escapeShellArgs makeFlags} -C "$KDIR" M="$PWD/${dir}" modules || {
          echo ${lib.escapeShellArg (describeBuildFailure kernel)} >&2
          exit 1
        }
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        make ${lib.escapeShellArgs makeFlags} -C "$KDIR" M="$PWD/${dir}" \
          INSTALL_MOD_PATH="$out" INSTALL_MOD_DIR=${installModDir} CONFIG_MODULE_COMPRESS_ALL= \
          modules_install
        runHook postInstall
      '';
      dontFixup = true;
      passthru.files = lib.genAttrs products (
        product:
        "${finalAttrs.finalPackage}/lib/modules/${kernel.modDirVersion}/${installModDir}/${product}"
      );
    });

  uapi-kbuild = lib.mapAttrs (
    _: kernel:
    kbuildModule {
      inherit kernel;
      dir = "tests/kbuild-uapi";
      products = [ "ftlproxy_uapi_check.ko" ];
    }
  ) ftlproxy.kernels;

  checkBuildFailureMessage =
    let
      inherit (ftlproxy.kernels) stable;
      failedBuild = pkgs.testers.testBuildFailure (kbuildModule {
        kernel = stable;
        dir = "tests/kbuild-unbuildable";
        products = [ "ftlproxy_unbuildable.ko" ];
      });
      expectedFacts = [
        "Linux ${stable.version}"
        ftlproxy.lib.stableKernelPackagesAttribute
      ];
    in
    pkgs.runCommand "ftlproxy-kbuild-build-failure-message" { } ''
      error=$(grep '^ftlproxy: ' ${failedBuild}/testBuildFailure.log)
      for fact in ${lib.escapeShellArgs expectedFacts}; do
        if [[ $error != *"$fact"* ]]; then
          echo "the error of the failed build does not name $fact: $error" >&2
          exit 1
        fi
      done
      touch "$out"
    '';

  kernelCrateLicense = "GPL-2.0-only OR GPL-3.0-only";
  checkKernelCrateLicenses =
    let
      otherwiseLicensed = lib.filter (name: crates.license name != kernelCrateLicense) kbuildCrates;
    in
    assert lib.assertMsg (otherwiseLicensed == [ ])
      "nix/areas/kbuild.nix: the guest module compiles ${lib.concatStringsSep ", " otherwiseLicensed}, whose Cargo.toml does not set license = \"${kernelCrateLicense}\"; the module is GPL-2.0-only and the host programs that include these crates are GPL-3.0-only";
    pkgs.runCommand "ftlproxy-kbuild-crate-licenses" { } ''touch "$out"'';
in
{
  inherit uapi-kbuild vendors-registrations;
  lib = {
    inherit kbuildEnv kbuildModule kernelClippy;
    cargoProjects = {
      lock-closure = lockClosureProject;
      registrations-gen = registrationsGenProject;
    };
  };
  checks = lib.mapAttrs' (name: lib.nameValuePair "uapi-kbuild-${name}") uapi-kbuild // {
    kbuild-build-failure-message = checkBuildFailureMessage;
    kbuild-crate-licenses = checkKernelCrateLicenses;
  };
}
