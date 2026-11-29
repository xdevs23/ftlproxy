// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::codec::Codec;
use crate::error::Error;

#[derive(Deserialize)]
struct Manifest {
    source: PathBuf,
    encoded: BTreeMap<Codec, EncodedManifest>,
}

#[derive(Deserialize)]
struct EncodedManifest {
    full: PathBuf,
    half: PathBuf,
}

pub(crate) struct Fixtures {
    source: PathBuf,
    encoded: BTreeMap<Codec, Encoded>,
}

struct Encoded {
    full: PathBuf,
    half: PathBuf,
}

impl Fixtures {
    pub(crate) fn read(dir: &Path) -> Result<Fixtures, Error> {
        let path = dir.join("manifest.json");
        let json = fs::read(&path).map_err(|source| Error::ReadFixtures {
            path: path.clone(),
            source,
        })?;
        let manifest = serde_json::from_slice(&json);
        let manifest = manifest.map_err(|source| Error::ParseFixtures { path, source })?;
        Fixtures::listed(dir, manifest)
    }

    fn listed(dir: &Path, manifest: Manifest) -> Result<Fixtures, Error> {
        let Manifest { source, encoded } = manifest;
        if let Some(codec) = Codec::all().find(|codec| !encoded.contains_key(codec)) {
            return Err(Error::MissingFixture { codec });
        }
        let encoded = encoded.into_iter().map(|(codec, files)| {
            let files = Encoded {
                full: dir.join(files.full),
                half: dir.join(files.half),
            };
            (codec, files)
        });
        Ok(Fixtures {
            source: dir.join(source),
            encoded: encoded.collect(),
        })
    }

    pub(crate) fn source(&self) -> &Path {
        &self.source
    }

    pub(crate) fn encoded(&self, codec: Codec) -> &Path {
        &self.encoded[&codec].full
    }

    pub(crate) fn encoded_half(&self, codec: Codec) -> &Path {
        &self.encoded[&codec].half
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Manifest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_manifest_lists_the_fixture_of_every_codec() {
        let json = r#"{"source": "source.mkv", "encoded": {
            "h264": {"full": "h264.mkv", "half": "h264-half.mkv"},
            "hevc": {"full": "hevc.mkv", "half": "hevc-half.mkv"},
            "vp9": {"full": "vp9.mkv", "half": "vp9-half.mkv"},
            "av1": {"full": "av1.mkv", "half": "av1-half.mkv"}}}"#;
        let fixtures = Fixtures::listed(Path::new("/fixtures"), manifest(json)).unwrap();
        assert_eq!(fixtures.source(), Path::new("/fixtures/source.mkv"));
        assert_eq!(fixtures.encoded(Codec::Av1), Path::new("/fixtures/av1.mkv"));
        assert_eq!(
            fixtures.encoded_half(Codec::Av1),
            Path::new("/fixtures/av1-half.mkv")
        );
        let without_av1 = r#"{"source": "source.mkv", "encoded": {
            "h264": {"full": "h264.mkv", "half": "h264-half.mkv"},
            "hevc": {"full": "hevc.mkv", "half": "hevc-half.mkv"},
            "vp9": {"full": "vp9.mkv", "half": "vp9-half.mkv"}}}"#;
        let missing = Fixtures::listed(Path::new("/fixtures"), manifest(without_av1));
        assert!(matches!(
            missing,
            Err(Error::MissingFixture { codec: Codec::Av1 })
        ));
    }
}
