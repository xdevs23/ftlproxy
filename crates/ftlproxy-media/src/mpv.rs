// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::path::Path;

use serde::Serialize;

const DECODER_LINE: &str = "ftlproxy-hwdec=";

const CONVERT_TO_THE_FORMAT_THAT_VAAPI_COPIES_BACK: &str = "--vf=format=nv12";

#[derive(Clone, Copy)]
pub(crate) enum Decoding {
    VaapiCopy,
    Software,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HardwareDecoder {
    VaapiCopy,
    No,
    Other(String),
}

impl From<&str> for HardwareDecoder {
    fn from(name: &str) -> HardwareDecoder {
        match name {
            "vaapi-copy" => HardwareDecoder::VaapiCopy,
            "no" => HardwareDecoder::No,
            other => HardwareDecoder::Other(other.to_owned()),
        }
    }
}

pub(crate) fn playback_args(
    video: &Path,
    device: &Path,
    decoding: Decoding,
    frames_dir: &Path,
) -> Vec<OsString> {
    let option = |name: &str, value: &Path| {
        let mut option = OsString::from(name);
        option.push(value);
        option
    };
    let mut args = vec![
        OsString::from("--no-config"),
        OsString::from("--vo=image"),
        OsString::from("--vo-image-format=png"),
        option("--vo-image-outdir=", frames_dir),
        OsString::from(format!(
            "--term-playing-msg={DECODER_LINE}${{hwdec-current}}"
        )),
        OsString::from(CONVERT_TO_THE_FORMAT_THAT_VAAPI_COPIES_BACK),
    ];
    match decoding {
        Decoding::VaapiCopy => args.extend([
            OsString::from("--hwdec=vaapi-copy"),
            OsString::from("--hwdec-software-fallback=no"),
            option("--vaapi-device=", device),
        ]),
        Decoding::Software => args.push(OsString::from("--hwdec=no")),
    }
    args.extend(["--untimed", "--audio=no"].map(OsString::from));
    args.push(video.into());
    args
}

pub(crate) fn decoder(stdout: &[u8]) -> Option<HardwareDecoder> {
    let mut lines = stdout.split(|byte| *byte == b'\n');
    let decoder = lines.find_map(|line| line.strip_prefix(DECODER_LINE.as_bytes()))?;
    std::str::from_utf8(decoder).ok().map(HardwareDecoder::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpv_writes_the_decoder_that_it_uses_on_a_line_of_its_own() {
        let stdout = "\u{25cf} Video  --vid=1  (h264 640x360 30 fps)\nftlproxy-hwdec=vaapi-copy\n";
        assert_eq!(decoder(stdout.as_bytes()), Some(HardwareDecoder::VaapiCopy));
        assert_eq!(decoder(b"ftlproxy-hwdec=no\n"), Some(HardwareDecoder::No));
        assert_eq!(
            decoder(b"ftlproxy-hwdec=vaapi\n"),
            Some(HardwareDecoder::Other("vaapi".to_owned()))
        );
        assert_eq!(decoder(b"Exiting... (End of file)\n"), None);
        assert_eq!(decoder(b"ftlproxy-hwdec=\xff\n"), None, "not UTF-8");
    }
}
