# SPDX-License-Identifier: GPL-3.0-only

{
  pkgs,
  lib,
  ftlproxy,
  ...
}:
let
  rate = 30;
  duration = 1;
  frames = toString (rate * duration);
  encoders = {
    h264 = [
      "libx264"
      "-crf"
      "18"
      "-threads"
      "1"
    ];
    hevc = [
      "libx265"
      "-crf"
      "20"
      "-x265-params"
      "pools=none:frame-threads=1:log-level=error"
    ];
    vp9 = [
      "libvpx-vp9"
      "-crf"
      "24"
      "-b:v"
      "0"
      "-threads"
      "1"
      "-row-mt"
      "0"
      "-cpu-used"
      "4"
    ];
    av1 = [
      "libaom-av1"
      "-crf"
      "24"
      "-cpu-used"
      "8"
      "-threads"
      "1"
      "-row-mt"
      "0"
    ];
  };
  manifest = (pkgs.formats.json { }).generate "manifest.json" {
    source = "source.mkv";
    encoded = lib.mapAttrs (codec: _: {
      full = "${codec}.mkv";
      half = "${codec}-half.mkv";
    }) encoders;
  };
in
{
  media-fixtures =
    pkgs.runCommand "ftlproxy-media-fixtures"
      {
        nativeBuildInputs = [
          pkgs.ffmpeg
          pkgs.jq
        ];
      }
      ''
        mkdir "$out"
        cp ${manifest} "$out/manifest.json"
        encode() {
          local output=$1
          shift
          ffmpeg -nostdin -hide_banner -v error -i "$out/source.mkv" -fflags +bitexact \
            -flags:v +bitexact -c:v "$@" "$output"
        }
        ffmpeg -nostdin -hide_banner -v error -f lavfi \
          -i testsrc2=size=640x360:rate=${toString rate}:duration=${toString duration},format=yuv420p \
          -map_metadata -1 -fflags +bitexact -flags:v +bitexact -c:v ffv1 "$out/source.mkv"
        ${lib.concatStrings (
          lib.mapAttrsToList (codec: encoder: ''
            encode "$out/${codec}.mkv" ${lib.escapeShellArgs encoder}
            encode "$out/${codec}-half.mkv" ${lib.escapeShellArgs encoder} -vf scale=320:180
          '') encoders
        )}
        for fixture in "$out"/*.mkv; do
          frames=$(ffprobe -v error -count_frames -select_streams v:0 \
            -show_entries stream=nb_read_frames -of csv=p=0 "$fixture")
          if [ "$frames" != ${frames} ]; then
            echo "$fixture has $frames frames, not ${frames}" >&2
            exit 1
          fi
        done
        for fixture in "$out"/*-half.mkv; do
          ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of json \
            "$fixture" | jq -e '.streams[0].width == 320 and .streams[0].height == 180'
        done
      '';

  checks.media-report =
    pkgs.runCommand "ftlproxy-media-report"
      {
        nativeBuildInputs = [
          ftlproxy.ftlproxy-media
          pkgs.jq
        ];
      }
      ''
        stops() {
          status=0
          ftlproxy-media --device "$TMPDIR/absent-render-node" --out "$TMPDIR/out" "$@" >report.json \
            || status=$?
          [ "$status" = 1 ]
          jq -e '.outcome == "failed" and .failed.operation == "read_device"
            and (.failed.path | test("absent-render-node"))' report.json
        }
        stops decode
        stops encode --codec h264
        stops transcode --from hevc --to h264
        stops playback --codec h264
        touch "$out"
      '';
}
