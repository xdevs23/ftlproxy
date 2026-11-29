# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  ftlproxy,
  ...
}:
let
  inherit (ftlproxy.kernels) stable;
  inherit (ftlproxy.lib) uapiGenerator;

  # nix-shell sets NIX_ENFORCE_PURITY=1 when it is unset (pkgs/stdenv/linux/default.nix of nixpkgs,
  # checked on 2026-11-26), and the linker wrapper then fails every link that uses a path outside
  # the store (`badPath` in pkgs/build-support/wrapper-common/utils.bash), such as the cache.
  generateOnEntry =
    variable: attribute:
    let
      inherit (ftlproxy.${attribute}) generatorArguments repositoryInputs;
      inherit (uapiGenerator) project cargoConfig;
      hashedPaths = lib.escapeShellArgs (project.paths ++ repositoryInputs);
    in
    ''
      ftlproxy_generate() {
        local root generator key cache out partial
        root=$(git rev-parse --show-toplevel) || return
        generator=$root/${project.dir}
        key=$(
          set -o pipefail
          cd "$root" && {
            echo ${cargoConfig} "$LIBCLANG_PATH" ${generatorArguments}
            find ${hashedPaths} -path ${project.dir}/target -prune \
              -o -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum
          } | sha256sum
        ) || return
        cache=''${XDG_CACHE_HOME:-$HOME/.cache}/ftlproxy
        out=$cache/${attribute}/''${key%% *}
        if [ ! -d "$out" ]; then
          mkdir -p "$cache/${attribute}" && partial=$(mktemp -d "$out.XXXXXX") || return
          (
            cd "$root" &&
              NIX_ENFORCE_PURITY=0 CARGO_TARGET_DIR=$cache/uapi-gen-target \
                cargo --config ${cargoConfig} run --quiet --frozen \
                --manifest-path "$generator/Cargo.toml" -- "$partial" ${generatorArguments}
          ) &&
            mv -T "$partial" "$out"
          rm -rf "$partial"
          [ -d "$out" ] || return
        fi
        export ${variable}=$out
      }
      if ! ftlproxy_generate; then
        echo "The sources of ${attribute} were not generated, as the error above says. Enter the" \
          "shell in a checkout of the repository, and correct the generator in ${project.dir}." >&2
        exit 1
      fi
      unset -f ftlproxy_generate
    '';
in
{
  shell = pkgs.mkShell (
    {
      packages = stable.moduleBuildDependencies ++ [
        pkgs.cargo
        ftlproxy.lib.kernelClippy
        pkgs.rustfmt
        pkgs.clang
        ftlproxy.qemu
      ];
      FTLPROXY_SYS_LINT_CLEAN = lib.getExe' ftlproxy.sys-lint-clean "ftlproxy-sys-lint-clean";
      LIBCLANG_PATH = "${lib.getLib pkgs.libclang}/lib";
      shellHook =
        generateOnEntry "FTLPROXY_UAPI_SRC" "uapi-src"
        + generateOnEntry "FTLPROXY_LEVELZERO_SRC" "levelzero-src";
      env = lib.removeAttrs (lib.mergeAttrsList (lib.attrValues ftlproxy.lib.crateEnv)) [
        "FTLPROXY_LEVELZERO_SRC"
      ];
    }
    // lib.removeAttrs (ftlproxy.lib.kbuildEnv stable) [ "FTLPROXY_UAPI_SRC" ]
  );
}
