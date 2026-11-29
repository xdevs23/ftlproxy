# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  cargo,
  buildPlatforms,
  ftlproxy,
  sourceDate,
  ...
}:
let
  toml = pkgs.formats.toml { };

  advisoryPin = lib.importJSON ../advisory-db.json;
  advisoryDbSource = pkgs.fetchFromGitHub {
    owner = "rustsec";
    repo = "advisory-db";
    inherit (advisoryPin) rev hash;
  };

  maxPinAgeDays = 30;
  secondsPerDay = 24 * 60 * 60;
  isPinTooOld = { sourceDate, pinDate }: sourceDate - pinDate > maxPinAgeDays * secondsPerDay;

  findUnlistedDirectories =
    { projects, directories }:
    lib.subtractLists (map (project: project.dir) (lib.attrValues projects)) directories;

  # url_to_db_path of cargo-deny 0.20.2:
  # https://github.com/EmbarkStudios/cargo-deny/blob/0.20.2/src/advisories/helpers/db.rs#L159-L176
  # (checked on 2026-11-22)
  cargoDenyDefaultDbDirectory = "advisory-db-3157b0e258782691";

  # Offline, cargo-deny reads the age of a database from .git/FETCH_HEAD only (get_fetch_time of
  # cargo-deny 0.20.2: https://github.com/EmbarkStudios/cargo-deny/blob/0.20.2/src/git.rs#L56-L106,
  # checked on 2026-11-22).
  installAdvisoryDbs = pkgs.writeShellApplication {
    name = "ftlproxy-install-advisory-dbs";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      database="$1/${cargoDenyDefaultDbDirectory}"
      mkdir --parents "$database/.git"
      cp --recursive --no-preserve=mode ${advisoryDbSource}/. "$database"
      touch --date=@${toString advisoryPin.lastModified} "$database/.git/FETCH_HEAD"
    '';
  };

  allowedLicenses = [
    "Apache-2.0"
    "BSD-3-Clause"
    "GPL-3.0-only"
    "ISC"
    "MIT"
    "MIT-0"
    "Unicode-3.0"
    "Zlib"
  ];

  denySettings = {
    graph = {
      targets = map (packages: packages.stdenv.hostPlatform.rust.rustcTarget) (
        lib.attrValues buildPlatforms
      );
      all-features = true;
    };
    advisories = {
      unsound = "all";
      disable-yank-checking = true;
      yanked = "deny";
      # cargo-deny 0.20.2 has no setting that turns the staleness check off (checked on 2026-11-22)
      maximum-db-staleness = "P100Y";
    };
    licenses = {
      include-dev = true;
      allow = allowedLicenses;
      unused-allowed-license = "allow";
    };
  };
  denyConfig = toml.generate "ftlproxy-deny.toml" denySettings;
  yankCheckConfig = toml.generate "ftlproxy-deny-yanks.toml" (
    lib.recursiveUpdate denySettings {
      advisories = {
        disable-yank-checking = false;
        db-path = "$FTLPROXY_ADVISORY_DBS";
      };
    }
  );

  recordCratesWithoutLicenseFile = ''
    packages="$NIX_BUILD_TOP/packages.json"
    cargo metadata --format-version 1 --locked --all-features |
      jq '[ .packages[]
            | select(.source != null)
            | { name, version, license, directory: (.manifest_path | rtrimstr("/Cargo.toml")) } ]' \
      > "$packages"
    mapfile -t directories < <(jq --raw-output '.[].directory' "$packages")
    find "''${directories[@]}" -mindepth 1 -maxdepth 1 \
      \( -iname '*licen[cs]e*' -o -iname 'copying*' -o -iname 'notice*' \) -printf '%h\n' |
      sort --unique > "$NIX_BUILD_TOP/directories-with-license-file"
    jq --rawfile licensed "$NIX_BUILD_TOP/directories-with-license-file" '
      ($licensed | split("\n")) as $licensed
      | [ .[] | select(.directory | IN($licensed[]) | not) | del(.directory) ]
      | sort_by(.name, .version)' "$packages" > "$out"
  '';

  denyCheck =
    name: project:
    cargo.vendoredCheck {
      name = "deny-${name}";
      inherit project;
      nativeBuildInputs = [
        pkgs.cargo-deny
        pkgs.jq
      ];
      script = ''
        export CARGO_HOME="$NIX_BUILD_TOP/cargo-home"
        ${lib.getExe installAdvisoryDbs} "$CARGO_HOME/advisory-dbs"
        cargo deny --offline --locked --config ${denyConfig} check advisories licenses
        ${recordCratesWithoutLicenseFile}
      '';
    };

  checkFailingWith =
    name: failure:
    pkgs.runCommand "ftlproxy-${name}" { } (
      if failure == null then
        ''touch "$out"''
      else
        ''
          echo ${lib.escapeShellArg failure} >&2
          exit 1
        ''
    );

  unlistedDirectories = findUnlistedDirectories {
    projects = ftlproxy.lib.cargoProjects;
    directories = source.directoriesContaining "Cargo.lock";
  };

  ruleTestFailures = lib.runTests {
    testPinPastTheLimitIsTooOld = {
      expr = isPinTooOld {
        sourceDate = (maxPinAgeDays + 1) * secondsPerDay;
        pinDate = 0;
      };
      expected = true;
    };
    testPinAtTheLimitIsNotTooOld = {
      expr = isPinTooOld {
        sourceDate = maxPinAgeDays * secondsPerDay;
        pinDate = 0;
      };
      expected = false;
    };
    testPinNewerThanTheSourceIsNotTooOld = {
      expr = isPinTooOld {
        sourceDate = 0;
        pinDate = secondsPerDay;
      };
      expected = false;
    };
    testDirectoryWithoutEntryIsUnlisted = {
      expr = findUnlistedDirectories {
        projects.workspace.dir = ".";
        directories = [
          "."
          "tools/extra"
        ];
      };
      expected = [ "tools/extra" ];
    };
    testDirectoriesWithEntriesAreListed = {
      expr = findUnlistedDirectories {
        projects = {
          workspace.dir = ".";
          extra.dir = "tools/extra";
        };
        directories = [
          "."
          "tools/extra"
        ];
      };
      expected = [ ];
    };
  };
in
{
  update-advisory-db = pkgs.writeShellApplication {
    name = "update-advisory-db";
    runtimeInputs = [
      pkgs.nix
      pkgs.jq
      pkgs.git
    ];
    text = ''
      cd "$(git rev-parse --show-toplevel)"
      pin=$(nix --extra-experimental-features 'nix-command flakes' flake prefetch --json github:rustsec/advisory-db |
        jq '{ rev: .locked.rev, hash: .hash, lastModified: .locked.lastModified }
          | if .rev and .hash and .lastModified then . else
              error("the output of nix flake prefetch lacks the revision, the hash or the commit date")
            end')
      printf '%s\n' "$pin" > nix/advisory-db.json
    '';
  };

  check-yanked-versions = pkgs.writeShellApplication {
    name = "check-yanked-versions";
    runtimeInputs = [
      pkgs.git
      pkgs.cargo
      pkgs.cargo-deny
    ];
    text = ''
      cd "$(git rev-parse --show-toplevel)"
      FTLPROXY_ADVISORY_DBS=$(mktemp --directory)
      export FTLPROXY_ADVISORY_DBS
      trap 'rm --recursive "$FTLPROXY_ADVISORY_DBS"' EXIT
      ${lib.getExe installAdvisoryDbs} "$FTLPROXY_ADVISORY_DBS"
      failed=()
      for dir in ${
        lib.escapeShellArgs (lib.mapAttrsToList (_: project: project.dir) ftlproxy.lib.cargoProjects)
      }; do
        cargo fetch --locked --manifest-path "$dir/Cargo.toml"
        cargo deny --offline --locked --manifest-path "$dir/Cargo.toml" --config ${yankCheckConfig} \
          check advisories || failed+=("$dir")
      done
      if (( ''${#failed[@]} )); then
        echo "check-yanked-versions: the reports above show a yanked version or an advisory in the lock files of ''${failed[*]}. In each of these directories, run \`cargo update -p <crate>\` for every crate that a report names, or update the dependency that requires it, then run this command again." >&2
        exit 1
      fi
    '';
  };

  lib = { inherit checkFailingWith; };

  checks =
    lib.mapAttrs' (
      name: project: lib.nameValuePair "deny-${name}" (denyCheck name project)
    ) ftlproxy.lib.cargoProjects
    // {
      advisory-db-age = checkFailingWith "advisory-db-age" (
        if
          isPinTooOld {
            inherit sourceDate;
            pinDate = advisoryPin.lastModified;
          }
        then
          "nix/areas/deny.nix: the pinned revision ${advisoryPin.rev} of the advisory database is ${
            toString ((sourceDate - advisoryPin.lastModified) / secondsPerDay)
          } days older than this source, and the limit is ${toString maxPinAgeDays} days. Run `nix run .#update-advisory-db` to use the newest database, then build the deny checks and run `nix run .#check-yanked-versions`: an advisory that the newer database contains fails the deny check of each project whose lock file it concerns."
        else
          null
      );

      cargo-projects-listed = checkFailingWith "cargo-projects-listed" (
        if unlistedDirectories == [ ] then
          null
        else
          "nix/areas/deny.nix: the directories ${lib.concatStringsSep ", " unlistedDirectories} contain a Cargo.lock but do not have an entry in lib.cargoProjects. Register each with cargo.project in the area that builds it, so that the deny checks cover it."
      );

      pin-age-and-listing-tests = checkFailingWith "pin-age-and-listing-tests" (
        if ruleTestFailures == [ ] then
          null
        else
          "nix/areas/deny.nix: the tests of the pin age and of the project list failed: ${builtins.toJSON ruleTestFailures}"
      );
    };
}
