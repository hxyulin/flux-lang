//! Writes a Fluxlib from its existing section and object buffers.

use std::io::{self, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{ARCHIVE_MAGIC, Error, Metadata, member_header, replace_file};

pub struct Objects<'a> {
    prefix: &'a [u8],
    objects: &'a [Vec<u8>],
    headers: Vec<String>,
}

impl<'a> Objects<'a> {
    pub fn new(objects: &'a [Vec<u8>]) -> Result<Self, Error> {
        let (prefix, headers) = match objects {
            [single] => (single.as_slice(), Vec::new()),
            _ => (
                ARCHIVE_MAGIC.as_slice(),
                objects
                    .iter()
                    .map(|object| member_header("unit.o/", object.len()))
                    .collect::<Result<_, _>>()?,
            ),
        };
        Ok(Self {
            prefix,
            objects,
            headers,
        })
    }

    fn parts(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(self.prefix).chain(self.headers.iter().zip(self.objects).flat_map(
            |(header, object)| [header.as_bytes(), object.as_slice(), padding(object.len())],
        ))
    }

    pub fn encoded_len(&self) -> usize {
        self.parts().map(<[u8]>::len).sum()
    }

    pub fn checksum(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        for part in self.parts() {
            hash.update(part);
        }
        hash.finalize().into()
    }
}

fn padding(length: usize) -> &'static [u8] {
    if length.is_multiple_of(2) { b"" } else { b"\n" }
}

pub fn encode_metadata(metadata: &Metadata) -> Result<Vec<u8>, String> {
    let (prefix, sections, length) = metadata.layout().map_err(|err| err.to_string())?;
    let mut bytes = Vec::with_capacity(ARCHIVE_MAGIC.len() + 60 + length + padding(length).len());
    write_metadata(&mut bytes, &prefix, &sections, length).map_err(|err| err.to_string())?;
    Ok(bytes)
}

pub fn write_atomic(
    path: &Path,
    metadata: &Metadata,
    objects: Option<&Objects<'_>>,
) -> io::Result<()> {
    let (prefix, sections, length) = metadata.layout().map_err(io::Error::other)?;
    replace_file(path, true, |file| {
        write_metadata(file, &prefix, &sections, length)?;
        if let Some(objects) = objects {
            let length = objects.encoded_len();
            let header = member_header("flux.o/", length).map_err(io::Error::other)?;
            file.write_all(header.as_bytes())?;
            for part in objects.parts() {
                if !part.is_empty() {
                    file.write_all(part)?;
                }
            }
            file.write_all(padding(length))?;
        }
        Ok(())
    })
}

/// Describes when to announce a private staging path and how to sync it.
pub struct ArchivePublication<'a> {
    pub announce: &'a dyn Fn() -> Result<(), String>,
    pub sync_cache: bool,
}

/// Writes the object member and the metadata prefix in parallel. Only the
/// final metadata section needs the finished object checksum.
/// Both members finish before readers can open the archive. A pipeline can
/// announce its private staging path while the sync finishes.
#[cfg(unix)]
pub fn write_overlapping(
    path: &Path,
    metadata: &Metadata,
    objects: &Objects<'_>,
    announce_stage: Option<ArchivePublication<'_>>,
    finish_linkage: impl FnOnce([u8; 32]) -> Result<Vec<u8>, String>,
) -> io::Result<()> {
    use std::os::unix::fs::FileExt;

    let (prefix, sections, metadata_length) = metadata.layout().map_err(io::Error::other)?;
    let (linkage, sections) = sections.split_last().expect("metadata contains linkage");
    let object_length = objects.encoded_len();
    let object_header = member_header("flux.o/", object_length).map_err(io::Error::other)?;
    let offset = ARCHIVE_MAGIC.len() + 60 + metadata_length + padding(metadata_length).len();
    let mut staged = None;
    replace_file(path, announce_stage.is_none(), |file| {
        let file = &*file;
        let write_objects = || -> io::Result<[u8; 32]> {
            super::time("archive object copy", || {
                let mut offset = offset as u64;
                let parts = std::iter::once(object_header.as_bytes())
                    .chain(objects.parts())
                    .chain(std::iter::once(padding(object_length)));
                for part in parts {
                    file.write_all_at(part, offset)?;
                    offset += part.len() as u64;
                }
                Ok::<_, io::Error>(())
            })?;
            Ok(super::time("object checksum write", || objects.checksum()))
        };
        std::thread::scope(|scope| {
            let writer = std::thread::Builder::new()
                .spawn_scoped(scope, write_objects)
                .ok();
            let mut output = file;
            let mut hash = super::time("archive metadata copy", || {
                write_metadata_prefix(&mut output, &prefix, sections, metadata_length)
            })?;
            let checksum = match writer {
                Some(writer) => writer.join().expect("archive object writer panicked")?,
                None => write_objects()?,
            };
            let bytes = finish_linkage(checksum).map_err(io::Error::other)?;
            if bytes.len() != linkage.bytes.len() {
                return Err(io::Error::other("archive metadata size changed"));
            }
            hash.update(&bytes);
            output.write_all(&bytes)?;
            write_metadata_end(&mut output, hash, metadata_length)
        })?;
        if let Some(announce) = announce_stage {
            staged = Some((file.try_clone()?, announce));
        }
        Ok(())
    })?;
    if let Some((file, publication)) = staged {
        (publication.announce)().map_err(io::Error::other)?;
        if publication.sync_cache {
            super::time("build cache file sync", || {
                rustix::io::retry_on_intr(|| rustix::fs::fsync(&file))
            })?;
        } else {
            super::time("artifact sync", || super::sync_before_later_writes(&file))?;
        }
    }
    Ok(())
}

fn write_metadata(
    output: &mut impl Write,
    prefix: &[u8],
    sections: &[&super::Section],
    length: usize,
) -> io::Result<()> {
    let hash = write_metadata_prefix(output, prefix, sections, length)?;
    write_metadata_end(output, hash, length)
}

fn write_metadata_prefix(
    output: &mut impl Write,
    prefix: &[u8],
    sections: &[&super::Section],
    length: usize,
) -> io::Result<Sha256> {
    let header = member_header("flux.meta/", length).map_err(io::Error::other)?;
    output.write_all(ARCHIVE_MAGIC)?;
    output.write_all(header.as_bytes())?;
    let mut hash = Sha256::new();
    for part in
        std::iter::once(prefix).chain(sections.iter().map(|section| section.bytes.as_slice()))
    {
        if !part.is_empty() {
            hash.update(part);
            output.write_all(part)?;
        }
    }
    Ok(hash)
}

fn write_metadata_end(output: &mut impl Write, hash: Sha256, length: usize) -> io::Result<()> {
    output.write_all(&hash.finalize())?;
    output.write_all(padding(length))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flib::{Archive, Section, pack_objects};

    #[test]
    fn writes_the_same_bytes_as_the_buffered_archive() {
        let scratch =
            crate::scratch::Scratch::new(std::env::temp_dir().join("flux-archive-stream"));
        let output = scratch.path().join("stream.flib");
        let metadata = Metadata {
            compiler: [4; 32],
            sections: (1..=9)
                .rev()
                .map(|tag| Section {
                    tag,
                    bytes: vec![tag as u8; tag as usize],
                })
                .collect(),
        };
        for objects in [
            None,
            Some(vec![]),
            Some(vec![vec![7]]),
            Some(vec![vec![1, 2], vec![3]]),
        ] {
            let packed = objects
                .clone()
                .map(|objects| pack_objects(objects).unwrap());
            let streamed = objects
                .as_deref()
                .map(|objects| Objects::new(objects).unwrap());
            assert_eq!(
                streamed.as_ref().map(Objects::checksum),
                packed.as_deref().map(super::super::digest)
            );
            let expected = Archive {
                metadata: metadata.encode().unwrap(),
                object: packed,
            }
            .encode()
            .unwrap();
            write_atomic(&output, &metadata, streamed.as_ref()).unwrap();
            assert_eq!(std::fs::read(&output).unwrap(), expected);
            #[cfg(unix)]
            if let Some(streamed) = &streamed {
                write_overlapping(&output, &metadata, streamed, None, |checksum| {
                    assert_eq!(checksum, streamed.checksum());
                    Ok(metadata.sections[0].bytes.clone())
                })
                .unwrap();
                assert_eq!(std::fs::read(&output).unwrap(), expected);
                assert!(
                    write_overlapping(&output, &metadata, streamed, None, |_| Ok(vec![])).is_err()
                );
                assert_eq!(std::fs::read(&output).unwrap(), expected);
                let staged = scratch.path().join("staged.flib");
                for sync_cache in [false, true] {
                    write_overlapping(
                        &staged,
                        &metadata,
                        streamed,
                        Some(ArchivePublication {
                            announce: &|| {
                                assert_eq!(std::fs::read(&staged).unwrap(), expected);
                                Ok(())
                            },
                            sync_cache,
                        }),
                        |_| Ok(metadata.sections[0].bytes.clone()),
                    )
                    .unwrap();
                }
            }
            if objects.is_none() {
                assert_eq!(encode_metadata(&metadata).unwrap(), expected);
            }
        }
    }
}
