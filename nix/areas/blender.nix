# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  source,
  ftlproxy,
  ...
}:
let
  inherit (ftlproxy.lib.vendorsGuest) blenders;

  scripts = source.only "ftlproxy-cycles-scripts" [ "tests/blender" ];

  runScript = blender: name: arguments: ''
    ${lib.getExe blender} --background --factory-startup --disable-autoexec --python-exit-code 1 \
      --python ${scripts}/tests/blender/${name} -- ${arguments}
  '';

  # Classroom by Christophe Seux: https://www.blender.org/download/demo-files/ lists it as
  # "Classroom By Christophe Seux. (CC0, 72 MB)" (checked on 2026-10-24). That listing is its only
  # licence statement: the archive has no licence file and gives no source for its textures and
  # its HDR environment map.
  classroom =
    pkgs.runCommand "ftlproxy-classroom"
      {
        src = pkgs.fetchurl {
          url = "https://download.blender.org/demo/test/classroom.zip";
          hash = "sha256-Dw7MWNRfErL0JypT4tjmkTVRjhbpVrEY8Qwg2Nz99eY=";
        };
        nativeBuildInputs = [ pkgs.unzip ];
        meta.license = lib.licenses.cc0;
      }
      ''
        unzip -q "$src" -d "$out"
      '';

  scenes = pkgs.runCommand "ftlproxy-cycles-scenes" { } ''
    mkdir "$out"
    export HOME=$TMPDIR
    ${runScript pkgs.blender "shapes_scene.py" "$out/shapes.blend"}
    ln -s ${classroom}/classroom "$out/classroom"
  '';

  cyclesFor =
    blender:
    pkgs.writeShellApplication {
      name = "ftlproxy-cycles";
      text = ''
        exec {report}>&1 1>&2
        if [ "''${1-}" = render ]; then
          shift
          set -- render --scenes ${scenes} "$@"
        fi
        exec ${runScript blender "cycles_render.py" ''--report-fd "$report" "$@"''}
      '';
    };

  ftlproxy-cycles = lib.mapAttrs (_: cyclesFor) blenders;
  cpuCycles = cyclesFor pkgs.blender;
in
{
  inherit blenders ftlproxy-cycles;
  blender = pkgs.blender;
  lib.cyclesFor = cyclesFor;

  checks.cycles-render =
    pkgs.runCommand "ftlproxy-cycles-render"
      {
        nativeBuildInputs = [
          cpuCycles
          pkgs.jq
        ];
      }
      ''
        export HOME=$TMPDIR
        render() {
          ftlproxy-cycles render --device CPU --output "$TMPDIR/out.png" --samples 1 --seed 1 "$@"
        }
        for blend in shapes.blend ${scenes}/shapes.blend; do
          render --blend "$blend" --width 16 --height 16 >report.json
          jq -e --arg blend ${scenes}/shapes.blend \
            '.blend == $blend and .settings == {width: 16, height: 16, samples: 1, seed: 1}' \
            report.json
        done
        status=0
        render --blend shapes.blend --width 0 --height 16 || status=$?
        [ "$status" = 1 ]
        ${runScript pkgs.blender "missing_image.py" "${scenes}/shapes.blend $TMPDIR/missing.blend"}
        status=0
        render --blend "$TMPDIR/missing.blend" --width 16 --height 16 || status=$?
        [ "$status" = 1 ]
        touch "$out"
      '';
}
