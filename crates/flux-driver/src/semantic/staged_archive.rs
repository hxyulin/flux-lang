//! Carries one checked archive across publication in a single package build.

use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::FreshArtifact;
use flux_metadata::flib::executable::Stamp;

pub(super) const MAX_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct StagedArchive {
    path: PathBuf,
    published: bool,
    checked: Option<CheckedArchive>,
}

struct CheckedArchive {
    artifact: Arc<FreshArtifact>,
    bytes: Vec<u8>,
    object: Range<usize>,
    matched: bool,
}

impl StagedArchive {
    pub(super) fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            published: false,
            checked: None,
        }
    }

    pub(super) fn remember(
        &mut self,
        path: &Path,
        artifact: &Arc<FreshArtifact>,
        bytes: Vec<u8>,
        object: Range<usize>,
    ) {
        if !self.published && self.path == path {
            self.checked = Some(CheckedArchive {
                artifact: artifact.clone(),
                bytes,
                object,
                matched: false,
            });
        }
    }

    pub(super) fn publish(&mut self, from: &Path, output: &Path) {
        if self.path == from {
            self.path = output.to_owned();
            self.published = true;
        }
    }

    pub(super) fn validate(&mut self, path: &Path) -> Option<Arc<FreshArtifact>> {
        if !self.published || self.path != path {
            return None;
        }
        let checked = self.checked.as_mut()?;
        // The rename and the build's timing cannot certify an unsettled
        // file. Compare every byte before reusing the decoded metadata.
        if same_bytes(path, &checked.bytes).unwrap_or(false) {
            checked.matched = true;
            Some(checked.artifact.clone())
        } else {
            self.checked = None;
            None
        }
    }

    pub(super) fn take_objects(&mut self, path: &Path) -> Option<Vec<u8>> {
        if self.path != path || !self.checked.as_ref()?.matched {
            return None;
        }
        let CheckedArchive {
            mut bytes, object, ..
        } = self.checked.take()?;
        // Give the linker the payload of the exact archive that passed the
        // freshness check, without opening the published file again.
        let length = object.len();
        bytes.copy_within(object, 0);
        bytes.truncate(length);
        Some(bytes)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn validated_objects(&self) -> Option<(&Path, &[u8])> {
        let checked = self.checked.as_ref().filter(|checked| checked.matched)?;
        Some((&self.path, &checked.bytes[checked.object.clone()]))
    }
}

pub(super) fn same_bytes(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mut buffer = vec![0; 128 * 1024];
    for expected in bytes.chunks(buffer.len()) {
        let part = &mut buffer[..expected.len()];
        file.read_exact(part)?;
        if part != expected {
            return Ok(false);
        }
    }
    let before = Stamp::of(&before);
    Ok(Stamp::of(&file.metadata()?) == before && Stamp::of(&std::fs::metadata(path)?) == before)
}

#[cfg(test)]
mod tests {
    use super::same_bytes;

    #[test]
    fn publication_comparison_detects_same_length_edits() {
        let scratch =
            crate::scratch::Scratch::new(std::env::temp_dir().join("flux-staged-archive-check"));
        let staged = scratch.path().join("staged.flib");
        let output = scratch.path().join("output.flib");
        let bytes = vec![7; 256 * 1024 + 3];
        std::fs::write(&staged, &bytes).unwrap();
        std::fs::rename(staged, &output).unwrap();
        assert!(same_bytes(&output, &bytes).unwrap());
        let mut modified = bytes.clone();
        *modified.last_mut().unwrap() = 8;
        std::fs::write(&output, &modified).unwrap();
        assert!(!same_bytes(&output, &bytes).unwrap());
    }
}
