# SPDX-License-Identifier: GPL-3.0-only

{ pkgs, ... }:
let
  system = pkgs.stdenv.hostPlatform.system;

  ultra-vm-display-test = pkgs.writeShellApplication {
    name = "ultra-vm-display-test";
    runtimeInputs = [
      pkgs.bash
      pkgs.cargo
      pkgs.coreutils
      pkgs.gawk
      pkgs.git
      pkgs.nix
      pkgs.procps
      pkgs.python3
      pkgs.rustc
      pkgs.stdenv.cc
      pkgs.util-linux
    ];
    text = ''
      usage() {
        cat <<'EOF'
      Usage: ultra-vm-display-test [OPTIONS]

      Verify ultra-vm Nix flake integration and host display export tests against a local ftlproxy checkout.

      Options:
        --repo <dir>           Local ftlproxy repository path (default: current git repository root)
        --cache <dir>          Clone directory for ultra-vm (default: <repo>/.cache/ultra-vm)
        --ultra-vm-url <url>   Git URL for ultra-vm (default: https://github.com/xdevs23/ultra-vm.git)
        --no-update            Skip git fetch when the ultra-vm clone already exists
        --build                Also run nix build --no-link on isolated-vm
        -h, --help             Show this help message and exit
      EOF
      }

      require_arg() {
        if [ "$#" -lt 2 ] || [ -z "$2" ]; then
          printf 'ultra-vm-display-test: %s requires a value\n' "$1" >&2
          exit 2
        fi
      }

      repo_root=""
      cache_dir=""
      ultra_vm_url="https://github.com/xdevs23/ultra-vm.git"
      update=true
      run_build=false

      while [ "$#" -gt 0 ]; do
        case "$1" in
          --repo)
            require_arg "$@"
            repo_root="$2"
            shift 2
            ;;
          --cache)
            require_arg "$@"
            cache_dir="$2"
            shift 2
            ;;
          --ultra-vm-url)
            require_arg "$@"
            ultra_vm_url="$2"
            shift 2
            ;;
          --no-update)
            update=false
            shift
            ;;
          --build)
            run_build=true
            shift
            ;;
          -h|--help)
            usage
            exit 0
            ;;
          *)
            printf 'ultra-vm-display-test: unknown argument: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
        esac
      done

      if [ -z "$repo_root" ]; then
        repo_root=$(git rev-parse --show-toplevel)
      else
        repo_root=$(git -C "$repo_root" rev-parse --show-toplevel)
      fi
      repo_root=$(realpath -- "$repo_root")

      if [ -z "$cache_dir" ]; then
        cache_dir="$repo_root/.cache/ultra-vm"
      else
        cache_dir=$(realpath --canonicalize-missing -- "$cache_dir")
      fi

      if [ ! -e "$cache_dir/.git" ]; then
        mkdir --parents "$(dirname "$cache_dir")"
        git clone --depth 1 "$ultra_vm_url" "$cache_dir"
      elif [ "$update" = true ]; then
        if [ -z "$(git -C "$cache_dir" status --porcelain)" ]; then
          git -C "$cache_dir" fetch --depth 1 "$ultra_vm_url" HEAD
          git -C "$cache_dir" checkout --force --detach FETCH_HEAD
        else
          printf 'ultra-vm-display-test: %s has local changes; skipping update\n' "$cache_dir" >&2
        fi
      fi

      nix_common=(--extra-experimental-features 'nix-command flakes')
      nix_override=(--no-write-lock-file --override-input ftlproxy "$repo_root")

      nix "''${nix_common[@]}" eval "''${nix_override[@]}" "$cache_dir#packages.${system}.isolated-vm.drvPath"
      nix "''${nix_common[@]}" eval "''${nix_override[@]}" "$cache_dir#packages.${system}.isolated-vm-guest.drvPath"

      if [ "$run_build" = true ]; then
        nix "''${nix_common[@]}" build --no-link "''${nix_override[@]}" "$cache_dir#packages.${system}.isolated-vm"
      fi

      target_dir=$(mktemp --directory -t ftlproxy-ultra-vm-XXXXXX)
      cleanup() {
        rm --recursive --force "$target_dir"
      }
      trap cleanup EXIT

      CARGO_TARGET_DIR="$target_dir" \
        python3 -m unittest discover -s "$cache_dir/tests" -p 'test_supervise.py' -v

      for crate in display-wire display-guest display-host; do
        cargo test --locked \
          --manifest-path "$cache_dir/crates/$crate/Cargo.toml" \
          --target-dir "$target_dir"
      done
    '';
  };
in
{
  inherit ultra-vm-display-test;
  checks.ultra-vm-display-test = ultra-vm-display-test;
}
