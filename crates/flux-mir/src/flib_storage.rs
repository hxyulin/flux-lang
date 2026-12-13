//! Backing storage for deferred function, closure, and constant records.

use flux_hir::flib::Error;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// Leave room for dependency discovery, the client socket, and host processes.
const MAX_OPEN_ARCHIVES: usize = 64;
static OPEN_ARCHIVES: AtomicUsize = AtomicUsize::new(0);

/// A read handle to the exact archive that supplied the validated records.
/// An atomic replacement of its path leaves this handle on the old archive.
#[derive(Debug)]
pub struct DeferredMirFile {
    file: Mutex<File>,
    checksum: fn(&[u8]) -> [u8; 32],
}

impl DeferredMirFile {
    /// Retains a handle when the budget and operating system allow it.
    pub fn retain(file: &File, checksum: fn(&[u8]) -> [u8; 32]) -> Option<Arc<Self>> {
        OPEN_ARCHIVES
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |open| {
                (open < MAX_OPEN_ARCHIVES).then_some(open + 1)
            })
            .ok()?;
        match file.try_clone() {
            Ok(file) => Some(Arc::new(Self {
                file: Mutex::new(file),
                checksum,
            })),
            Err(_) => {
                OPEN_ARCHIVES.fetch_sub(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Returns metadata for the retained archive, even after a rename.
    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.file
            .lock()
            .expect("deferred archive file poisoned")
            .metadata()
    }

    pub fn read_at(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; length];
        let mut file = self.file.lock().expect("deferred archive file poisoned");
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

impl Drop for DeferredMirFile {
    fn drop(&mut self) {
        OPEN_ARCHIVES.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The source of deferred records whose section was already validated.
#[derive(Clone, Debug)]
pub struct DeferredBytes(Storage);

#[derive(Clone, Debug)]
enum Storage {
    Memory(Arc<Vec<u8>>),
    File {
        file: Arc<DeferredMirFile>,
        offset: u64,
        length: usize,
    },
}

#[derive(Clone, Debug)]
pub(super) struct DeferredSpan {
    range: Range<usize>,
    hash: Option<[u8; 32]>,
}

impl From<Arc<Vec<u8>>> for DeferredBytes {
    fn from(bytes: Arc<Vec<u8>>) -> Self {
        Self(Storage::Memory(bytes))
    }
}

impl DeferredBytes {
    /// Uses file-relative offsets into a validated section.
    pub fn file(file: Arc<DeferredMirFile>, offset: u64, length: usize) -> Self {
        Self(Storage::File {
            file,
            offset,
            length,
        })
    }

    pub(super) fn len(&self) -> usize {
        match &self.0 {
            Storage::Memory(bytes) => bytes.len(),
            Storage::File { length, .. } => *length,
        }
    }

    pub(super) fn span(&self, range: Range<usize>, bytes: &[u8]) -> DeferredSpan {
        debug_assert_eq!(range.len(), bytes.len());
        DeferredSpan {
            range,
            hash: match &self.0 {
                Storage::Memory(_) => None,
                Storage::File { file, .. } => Some((file.checksum)(bytes)),
            },
        }
    }

    pub(super) fn read(&self, span: &DeferredSpan) -> Result<Cow<'_, [u8]>, Error> {
        match &self.0 {
            Storage::Memory(bytes) => Ok(Cow::Borrowed(&bytes[span.range.clone()])),
            Storage::File { file, offset, .. } => {
                let start = offset
                    .checked_add(span.range.start as u64)
                    .ok_or(Error::new("invalid deferred MIR file offset"))?;
                let bytes = file
                    .read_at(start, span.range.len())
                    .map_err(|_| Error::new("cannot read deferred MIR from archive"))?;
                if Some((file.checksum)(&bytes)) != span.hash {
                    return Err(Error::new("deferred MIR archive bytes changed"));
                }
                Ok(Cow::Owned(bytes))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_backed_mir_uses_the_validated_file_and_rejects_changed_bytes() {
        use std::io::Write;

        let candidate =
            std::env::temp_dir().join(format!("flux-mir-{}-backing", std::process::id()));
        let original = candidate.with_extension("original");
        std::fs::write(&candidate, b"headerverifiedmir").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&candidate)
            .unwrap();
        let mut writer = file.try_clone().unwrap();
        let backing = DeferredMirFile::retain(&file, flux_hir::flib::digest).unwrap();
        let bytes = DeferredBytes::file(backing, 6, 11);
        let verified = bytes.span(0..8, b"verified");
        assert_eq!(bytes.read(&verified).unwrap().as_ref(), b"verified");

        std::fs::rename(&candidate, &original).unwrap();
        std::fs::write(&candidate, b"headerreplacement").unwrap();
        assert_eq!(bytes.read(&verified).unwrap().as_ref(), b"verified");

        use std::io::{Seek, SeekFrom};
        writer.seek(SeekFrom::Start(6)).unwrap();
        writer.write_all(b"changed!").unwrap();
        assert!(bytes.read(&verified).is_err());

        drop(bytes);
        drop(writer);
        std::fs::remove_file(candidate).unwrap();
        std::fs::remove_file(original).unwrap();
    }
}
