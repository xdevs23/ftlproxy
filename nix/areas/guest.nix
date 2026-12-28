# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  buildPlatforms,
  ftlproxy,
  ...
}:
let
  inherit (ftlproxy.lib) vendorsGuest;

  initModules = [
    "virtio_pci"
    "virtio_blk"
    "erofs"
    "9p"
    "9pnet_virtio"
  ]
  ++ vendorsGuest.kernelModules;

  initramfs =
    kernel:
    pkgs.runCommand "ftlproxy-guest-initramfs-${kernel.modDirVersion}"
      {
        nativeBuildInputs = [
          pkgs.kmod
          pkgs.cpio
          pkgs.xz
        ];
      }
      ''
        mkdir -p root/{bin,modules,dev,proc,sys,run,tmp,etc,in,out,nix/store}
        cd root
        install -m755 ${buildPlatforms.staticMusl.busybox}/bin/busybox bin/busybox
        for applet in $(bin/busybox --list); do
          ln -s busybox "bin/$applet"
        done
        install -m755 ${ftlproxy.ftlproxy-init}/bin/ftlproxy-init init

        index=0
        for module in ${lib.escapeShellArgs initModules}; do
          modprobe --dirname ${kernel.modules} --set-version ${kernel.modDirVersion} \
            --show-depends "$module"
        done | awk '$1 == "insmod" && !seen[$2]++ { print $2 }' | while read -r file; do
          name=$(basename "$file" .ko.xz)
          xz -dc "$file" > "modules/$(printf %02d "$index")-$name.ko"
          index=$((index + 1))
        done

        mkdir -p "$out"
        find . -print0 | LC_ALL=C sort -z \
          | cpio --null --create --format=newc --owner=0:0 --reproducible --quiet > "$out/initrd"
      '';

  vendorsMesa =
    (pkgs.mesa.override {
      galliumDrivers = vendorsGuest.mesa.galliumDrivers ++ [ "zink" ];
      inherit (vendorsGuest.mesa) vulkanDrivers;
    }).overrideAttrs
      (old: {
        mesonFlags = old.mesonFlags ++ [ (lib.mesonEnable "gallium-va" vendorsGuest.mesa.galliumVa) ];
        postInstall = old.postInstall + ''
          mkdir -p "$spirv2dxil"
        '';
      });

  # Without DEQP_USE_HEADLESS, deqp-vk reports every case of dEQP-VK.wsi.headless as not supported
  # (framework/platform/CMakeLists.txt of vulkan-cts-1.4.6.1, checked on 2026-10-26).
  vulkan-cts = pkgs.vulkan-cts.overrideAttrs (old: {
    cmakeFlags = old.cmakeFlags ++ [ (lib.cmakeBool "DEQP_USE_HEADLESS" true) ];
  });

  planPrograms = [
    pkgs.clinfo
    pkgs.drm_info
    pkgs.vulkan-tools
    pkgs.pciutils
    ftlproxy.ftlproxy-clcompute
    ftlproxy.ftlproxy-plan
    ftlproxy.ftlproxy-probe
    ftlproxy.ftlproxy-vkcompute
    ftlproxy.ftlproxy-vklist
    ftlproxy.ftlproxy-zecompute
  ];

  basePackagesWith =
    mesa:
    planPrograms
    ++ vendorsGuest.drivers
    ++ vendorsGuest.programs
    ++ [
      mesa
      pkgs.vulkan-loader
      pkgs.systemdMinimal
    ];

  vendorsVulkanEnvironment = driverRoot: {
    # The Vulkan loader splits the list at colons (docs/LoaderDriverInterface.md of vulkan-loader
    # 1.4.363.0, checked on 2026-11-23).
    VK_DRIVER_FILES = lib.concatMapStringsSep ":" (
      icd: "${driverRoot}/share/vulkan/icd.d/${icd}"
    ) vendorsGuest.vulkanIcds;
  };

  vendorsDriverEnvironment =
    driverRoot:
    vendorsVulkanEnvironment driverRoot
    // {
      # The Level Zero loader splits the list at commas (source/loader/linux/driver_discovery_lin.cpp
      # of level-zero v1.34.0, checked on 2026-11-26).
      ZE_ENABLE_ALT_DRIVERS = lib.concatStringsSep "," vendorsGuest.levelZeroDrivers;
    };

  guestEnvironment = vendorsDriverEnvironment "@profile@" // {
    PATH = "@profile@/bin:/bin";
    XDG_DATA_DIRS = "@profile@/share";
    OCL_ICD_VENDORS = "@profile@/etc/OpenCL/vendors";
  };

  baseEnvironment =
    let
      setTwice = lib.intersectLists (lib.attrNames guestEnvironment) (
        lib.attrNames vendorsGuest.environment
      );
    in
    assert lib.assertMsg (
      setTwice == [ ]
    ) "nix/areas/guest.nix: the vendors set ${toString setTwice}, which the guest sets itself";
    guestEnvironment // vendorsGuest.environment;

  copyingEnvironment = (pkgs.formats.json { }).generate "ftlproxy-guest-environment-copying.json" (
    vendorsGuest.copyingEnvironment
  );

  closure =
    name: parts:
    let
      environment = (pkgs.formats.json { }).generate "ftlproxy-guest-environment.json" (
        baseEnvironment // lib.mergeAttrsList (map (part: part.environment or { }) parts)
      );
      profile = pkgs.buildEnv {
        name = "ftlproxy-guest-${name}";
        paths = lib.concatMap (part: part.packages) parts;
        pathsToLink = [
          "/bin"
          "/etc/OpenCL"
          "/lib/systemd"
          "/lib/udev"
          "/share/vulkan"
        ]
        ++ lib.concatMap (part: part.links or [ ]) parts;
        postBuild = ''
          mkdir -p "$out/etc/ftlproxy"
          substitute ${environment} "$out/etc/ftlproxy/environment.json" --subst-var-by profile "$out"
          substitute ${copyingEnvironment} "$out/etc/ftlproxy/environment-copying.json" \
            --subst-var-by profile "$out"
        '';
      };
    in
    storeImage name profile;

  storeImage =
    name: profile:
    let
      paths = pkgs.closureInfo { rootPaths = [ profile ]; };
    in
    pkgs.runCommand "ftlproxy-guest-closure-${name}"
      {
        nativeBuildInputs = [ pkgs.erofs-utils ];
        passthru = { inherit profile; };
      }
      ''
        mkdir root
        xargs -a ${paths}/store-paths cp -a -t root
        mkdir -p "$out"
        mkfs.erofs -zlz4 --all-root -T0 -U00000000-0000-0000-0000-000000000000 --quiet \
          "$out/closure.erofs" root
      '';

  graphics = {
    packages = basePackagesWith vendorsMesa ++ [
      ftlproxy.ftlproxy-gltest
      ftlproxy.ftlproxy-vkdraw
      vulkan-cts
      ftlproxy.ftlproxy-vkray
      ftlproxy.ftlproxy-orbit-yard
    ];
    links = [
      "/lib/gbm"
      "/share/glvnd"
    ];
    environment = {
      __EGL_VENDOR_LIBRARY_FILENAMES = "@profile@/share/glvnd/egl_vendor.d/50_mesa.json";
      GBM_BACKENDS_PATH = "@profile@/lib/gbm";
    };
  };

  desktop = {
    packages = [
      pkgs.sway-unwrapped
      pkgs.grim
      pkgs.wf-recorder
      (lib.getBin pkgs.ffmpeg)
      ftlproxy.ftlproxy-desktop
    ];
    environment.FONTCONFIG_FILE = "${pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; }}";
  };

  media = {
    packages = vendorsGuest.media.packages ++ [
      pkgs.libva-utils
      pkgs.ffmpeg
      pkgs.mpv-unwrapped
      ftlproxy.ftlproxy-media
    ];
    links = [ "/lib/dri" ];
    environment.LIBVA_DRIVERS_PATH = "@profile@/lib/dri";
  };

  guest-initramfs = lib.mapAttrs (_: initramfs) ftlproxy.kernels;
  guest-closure-base = closure "base" [ { packages = basePackagesWith pkgs.mesa; } ];

  guest-closure-blender = lib.mapAttrs (
    vendor: cycles:
    closure "blender-${vendor}" [
      {
        packages = basePackagesWith pkgs.mesa ++ [
          (lib.getBin pkgs.openimageio)
          cycles
        ];
      }
    ]
  ) ftlproxy.ftlproxy-cycles;

  guest-closure-graphics = closure "graphics" [
    graphics
    desktop
  ];
  guest-closure-media = closure "media" [
    graphics
    desktop
    media
  ];

  guest-closure-solari = closure "solari" [
    graphics
    { packages = [ ftlproxy.ftlproxy-solari-probe ]; }
  ];

  nixosTestSystem =
    name: kernel:
    let
      inherit
        (ftlproxy.lib.nixosGuest kernel [
          (import ../nixos/test-guest.nix {
            inherit (ftlproxy) ftlproxy-plan;
            programs = planPrograms ++ vendorsGuest.programs;
            vulkanEnvironment = vendorsVulkanEnvironment "/run/opengl-driver";
            shares = builtins.fromTOML (builtins.readFile ../../crates/ftlproxy-guest-shares/shares.toml);
          })
        ])
        config
        ;
      inherit (config.system) build;
    in
    {
      kernel = {
        image = "${build.kernel}/${config.system.boot.loader.kernelFile}";
        initramfs = "${build.initialRamdisk}/${config.system.boot.loader.initrdFile}";
      };
      store_image = "${storeImage "nixos-${name}" build.toplevel}/closure.erofs";
      toplevel = "${build.toplevel}";
      kernel_params = config.boot.kernelParams;
    };

  testGuest = closure: _kernels: {
    kind = "test";
    image = "${closure}/closure.erofs";
    profile = "${closure.profile}";
  };

  manifestOf =
    modules: qemu: file: kernels: closures:
    (pkgs.formats.json { }).generate file {
      qemu = lib.getExe' qemu "qemu-system-x86_64";
      kernels = lib.mapAttrs (name: kernel: {
        image = "${kernel}/bzImage";
        initramfs = "${guest-initramfs.${name}}/initrd";
        module = modules.${name}.file;
      }) kernels;
      closures = lib.mapAttrs (_: closureFor: closureFor kernels) closures;
    };

  manifest = manifestOf ftlproxy.module;

  manifests = suffix: closures: {
    "guests${suffix}" =
      manifest ftlproxy.qemu "ftlproxy-guests${suffix}.json" ftlproxy.kernels
        closures;
    "host-guests${suffix}" =
      manifest ftlproxy.qemu-stock "ftlproxy-host-guests${suffix}.json" ftlproxy.kernels
        closures;
  };

  nixosClosure = kernelParams: kernels: {
    kind = "nixos";
    systems = lib.mapAttrs (
      name: kernel:
      let
        system = nixosTestSystem name kernel;
      in
      system // { kernel_params = system.kernel_params ++ kernelParams; }
    ) kernels;
  };

  # systemd.set_credential_binary= of https://www.freedesktop.org/software/systemd/man/latest/systemd.html,
  # and systemd.extra-unit.* and systemd.unit-dropin.* of
  # https://www.freedesktop.org/software/systemd/man/latest/systemd-debug-generator.html (checked on
  # 2026-11-24).
  unitRequiringMissingServiceBase64 = "W1VuaXRdClJlcXVpcmVzPWZ0bHByb3h5LW1pc3Npbmcuc2VydmljZQo=";
  unitRequiringBetweenTargetBase64 = "W1VuaXRdClJlcXVpcmVzPWZ0bHByb3h5LWJldHdlZW4udGFyZ2V0Cg==";

  nixosFailureManifests = manifests "-nixos-failures" (
    lib.mapAttrs (_: nixosClosure) {
      nixos = [ ];
      plan-requires-missing-unit = [
        "systemd.set_credential_binary=systemd.unit-dropin.ftlproxy-plan.service:${unitRequiringMissingServiceBase64}"
      ];
      plan-requires-unit-that-requires-missing-unit = [
        "systemd.set_credential_binary=systemd.extra-unit.ftlproxy-between.target:${unitRequiringMissingServiceBase64}"
        "systemd.set_credential_binary=systemd.unit-dropin.ftlproxy-plan.service:${unitRequiringBetweenTargetBase64}"
      ];
      share-tag-missing = [
        "systemd.mount-extra=ftlproxy-missing:/missing:9p:trans=virtio,version=9p2000.L"
      ];
      initrd-mount-fails = [
        "rd.systemd.mount-extra=ftlproxy-missing:/sysroot/missing:9p:trans=virtio,version=9p2000.L"
      ];
    }
  );

  sharingManifests = manifests "-sharing" {
    inherit (manifestGuests."") base;
    inherit (manifestGuests."-nixos") nixos;
  };

  host-guests-spike =
    manifestOf ftlproxy.spike-module ftlproxy.qemu-stock "ftlproxy-host-guests-spike.json"
      ftlproxy.kernels
      { inherit (manifestGuests."") base; };

  manifestGuests = {
    "" = {
      base = testGuest guest-closure-base;
    };
    "-blender" = lib.mapAttrs' (
      vendor: guestClosure: lib.nameValuePair "blender-${vendor}" (testGuest guestClosure)
    ) guest-closure-blender;
    "-workloads" = {
      graphics = testGuest guest-closure-graphics;
      media = testGuest guest-closure-media;
    };
    "-solari" = {
      solari = testGuest guest-closure-solari;
    };
    "-nixos" = {
      nixos = nixosClosure [ ];
    };
  };

  hostHarnessName = suffix: "host-harness${suffix}";

  batch-sources = source.only "ftlproxy-batch-sources" [
    "tests/plans"
    "tests/snapshots"
    gpuCheckDeclarationFile
  ];

  hostHarness =
    name: hostManifest: arguments:
    ftlproxy.lib.wrappedHarness name (
      [
        "--set"
        "FTLPROXY_GUESTS"
        "${hostManifest}"
        "--set"
        "FTLPROXY_BATCH_SOURCES"
        "${batch-sources}"
      ]
      ++ arguments
    );

  guestSetOutputs = lib.concatMapAttrs (
    suffix: guests:
    let
      guestManifests = manifests suffix guests;
    in
    guestManifests
    // {
      ${hostHarnessName suffix} =
        hostHarness "ftlproxy-host-harness${suffix}" guestManifests."host-guests${suffix}"
          [ ];
    }
  ) manifestGuests;

  hostClosuresOf =
    guestSets:
    lib.foldlAttrs
      (
        hosted: suffix: guests:
        let
          taken = lib.attrNames (lib.intersectAttrs guests hosted.closures);
        in
        {
          closures = hosted.closures // guests;
          refusals =
            hosted.refusals
            ++ lib.optional (taken != [ ]) {
              fault = "closure-defined-twice";
              guestSet = suffix;
              closures = taken;
            };
        }
      )
      {
        closures = { };
        refusals = [ ];
      }
      guestSets;

  gpuCheckDeclarationFile = "tests/gpu-check.toml";

  refusalMessage =
    file: refusal:
    {
      closure-defined-twice = "manifestGuests.\"${refusal.guestSet}\" defines the closures ${toString refusal.closures} a second time";
      unknown-closure = "${file} names the closure ${refusal.closure}, which no guest set of manifestGuests defines";
      unknown-kernel = "${file} names the kernel ${refusal.kernel}, which the flake does not build";
      missing-plans = "${file} names the plans ${toString refusal.plans}, which do not exist";
    }
    .${refusal.fault};

  gpuCheckOf =
    { file, declaration }:
    guestSets:
    let
      hosted = hostClosuresOf guestSets;
      kernels = lib.intersectAttrs { ${declaration.kernel} = null; } ftlproxy.kernels;
      declaredClosures = lib.unique (map (batch: batch.closure) declaration.batches);
      closures = lib.filterAttrs (name: _: lib.elem name declaredClosures) hosted.closures;
      unknownClosures = lib.subtractLists (lib.attrNames closures) declaredClosures;
      missingPlans = lib.filter (plan: !builtins.pathExists (../.. + "/${plan}")) (
        lib.concatMap (batch: batch.plans) declaration.batches
      );
      refusals =
        hosted.refusals
        ++ map (closure: {
          fault = "unknown-closure";
          inherit closure;
        }) unknownClosures
        ++ lib.optional (kernels == { }) {
          fault = "unknown-kernel";
          inherit (declaration) kernel;
        }
        ++ lib.optional (missingPlans != [ ]) {
          fault = "missing-plans";
          plans = missingPlans;
        };
    in
    {
      inherit refusals;
      app =
        assert lib.assertMsg (refusals == [ ]) (
          lib.concatMapStringsSep "\n" (refusalMessage file) refusals
        );
        hostHarness "ftlproxy-gpu-check"
          (manifest ftlproxy.qemu-stock "ftlproxy-gpu-check-guests.json" kernels closures)
          [
            "--argv0"
            "gpu-check"
            "--add-flags"
            "gpu-check"
          ];
    };

  gpuCheckDeclaration = builtins.fromTOML (builtins.readFile (../.. + "/${gpuCheckDeclarationFile}"));
  gpu-check =
    (gpuCheckOf {
      file = gpuCheckDeclarationFile;
      declaration = gpuCheckDeclaration;
    } manifestGuests).app;

  refusedGpuChecks = {
    unknown-closure = {
      declaration = gpuCheckDeclaration // {
        batches = map (batch: batch // { closure = "missing"; }) gpuCheckDeclaration.batches;
      };
      guestSets = manifestGuests;
      refusal = {
        fault = "unknown-closure";
        closure = "missing";
      };
    };
    unknown-kernel = {
      declaration = gpuCheckDeclaration // {
        kernel = "k0_0";
      };
      guestSets = manifestGuests;
      refusal = {
        fault = "unknown-kernel";
        kernel = "k0_0";
      };
    };
    missing-plan = {
      declaration = gpuCheckDeclaration // {
        batches = gpuCheckDeclaration.batches ++ [
          {
            name = "missing";
            closure = "base";
            residency = "mirrored";
            plans = [ "tests/plans/missing.toml" ];
          }
        ];
      };
      guestSets = manifestGuests;
      refusal = {
        fault = "missing-plans";
        plans = [ "tests/plans/missing.toml" ];
      };
    };
    closure-defined-twice = {
      declaration = gpuCheckDeclaration;
      guestSets = manifestGuests // {
        "-again" = { inherit (manifestGuests."") base; };
      };
      refusal = {
        fault = "closure-defined-twice";
        guestSet = "-again";
        closures = [ "base" ];
      };
    };
  };

  checkGpuCheckRefuses =
    name:
    {
      declaration,
      guestSets,
      refusal,
    }:
    let
      refused = gpuCheckOf {
        file = gpuCheckDeclarationFile;
        inherit declaration;
      } guestSets;
    in
    assert lib.assertMsg (refused.refusals == [ refusal ])
      "nix/areas/guest.nix: the GPU check of ${name} is refused with ${builtins.toJSON refused.refusals}, not with ${builtins.toJSON [ refusal ]}";
    assert lib.assertMsg (
      !(builtins.tryEval refused.app.drvPath).success
    ) "nix/areas/guest.nix: the GPU check of ${name} evaluates";
    pkgs.runCommand "ftlproxy-gpu-check-refuses-${name}" { } ''touch "$out"'';
in
{
  inherit
    batch-sources
    gpu-check
    guest-initramfs
    guest-closure-base
    guest-closure-blender
    guest-closure-graphics
    guest-closure-media
    guest-closure-solari
    host-guests-spike
    ;

  lib.hostHarnessNames = map hostHarnessName (lib.attrNames manifestGuests);
  checks = {
    inherit gpu-check;
    inherit (guestSetOutputs) host-harness host-guests-nixos;
    inherit (nixosFailureManifests) host-guests-nixos-failures;
    inherit (sharingManifests) host-guests-sharing;
    inherit host-guests-spike;
  }
  // lib.mapAttrs' (
    name: refused: lib.nameValuePair "gpu-check-refuses-${name}" (checkGpuCheckRefuses name refused)
  ) refusedGpuChecks;
}
// guestSetOutputs
// nixosFailureManifests
// sharingManifests
