//! Publishes a JIT image by patching a private copy-on-write clone.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::ops::Range;
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use blake3::hazmat::{self, ChainingValue, HasherExt, Mode};
use rustix::fs::{self as sys, CloneFlags};

use super::image_range;
use crate::artifact_cache::{ImageObjectRevision, ImagePatch};

const BLOCK_BYTES: u64 = 1 << 20;

struct RetainedImage {
    output: PathBuf,
    file: File,
    length: u64,
    digest: blake3::Hash,
    blocks: Vec<ChainingValue>,
    layout: Option<Vec<Part>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Part {
    range: Range<u64>,
    revision: Option<ImageObjectRevision>,
}

fn layout(parts: &[&[u8]], objects: &[Option<ImageObjectRevision>]) -> Option<Vec<Part>> {
    // The image header comes first, then a header, payload and padding per object.
    if parts.len() != 1 + 3 * objects.len() {
        return None;
    }
    let mut offset = 0;
    let layout = parts
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let start = offset;
            offset += bytes.len() as u64;
            let revision = if index % 3 == 2 {
                objects[index / 3]
            } else {
                Some(ImageObjectRevision::Digest(blake3::hash(bytes).into()))
            };
            Part {
                range: start..offset,
                revision,
            }
        })
        .collect();
    Some(layout)
}

fn changed_blocks(current: &[Part], length: u64, prior: &RetainedImage) -> Option<Vec<bool>> {
    let previous = prior.layout.as_ref()?;
    if current.len() != previous.len() {
        return None;
    }
    let mut changed = vec![false; length.div_ceil(BLOCK_BYTES) as usize];
    for (part, old) in current.iter().zip(previous) {
        // BLAKE3 chaining values also bind the input offset. Identical bytes
        // that moved to a different block still need to be hashed.
        if !part.range.is_empty() && (part.revision.is_none() || part != old) {
            let first = part.range.start / BLOCK_BYTES;
            let end = part.range.end.div_ceil(BLOCK_BYTES);
            changed[first as usize..end as usize].fill(true);
        }
    }
    let boundary = length.min(prior.length);
    if length != prior.length && !boundary.is_multiple_of(BLOCK_BYTES) {
        // A partially filled block has a different length after resizing.
        changed[(boundary / BLOCK_BYTES) as usize] = true;
    }
    Some(changed)
}

static LAST: Mutex<Option<Arc<RetainedImage>>> = Mutex::new(None);

pub(super) fn clear_cache() {
    *LAST.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

pub(super) fn enabled() -> bool {
    crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_JIT_CLONE_IMAGE").is_some()
}

pub(super) fn restore(output: &Path, digest: &[u8; 32]) -> io::Result<()> {
    let retained = LAST
        .lock()
        .expect("JIT image cache poisoned")
        .as_ref()
        .filter(|prior| prior.output == output && prior.digest.as_bytes() == digest)
        .cloned()
        .ok_or_else(|| io::Error::other("no retained JIT image"))?;
    let stage = Stage::beside(output)?;
    let published = stage.0.join("image");
    sys::fclonefileat(
        &retained.file,
        sys::CWD,
        &published,
        CloneFlags::NOOWNERCOPY,
    )?;
    fs::rename(published, output)
}

pub(super) struct WrittenImage {
    pub(super) digest: blake3::Hash,
    pub(super) written: u64,
    pub(super) hashed: u64,
}

pub(super) fn write(
    image: &flux_codegen::jit::Image<'_>,
    parts: &[&[u8]],
    output: &Path,
    length: u64,
    workers: usize,
    revisions: Option<&[Option<ImageObjectRevision>]>,
) -> io::Result<WrittenImage> {
    let update = |hash: &mut blake3::Hasher, offset, length| {
        image_range(parts, offset, length, |bytes| {
            hash.update(bytes);
            Ok(())
        })
    };
    let layout = revisions.and_then(|revisions| layout(parts, revisions));
    let previous = LAST
        .lock()
        .expect("JIT image cache poisoned")
        .as_ref()
        .filter(|prior| prior.output == output)
        .cloned();
    let changed = previous
        .as_ref()
        .zip(layout.as_deref())
        .and_then(|(prior, layout)| changed_blocks(layout, length, prior));
    let stage = Stage::beside(output)?;
    let base = stage.0.join("base");
    let (blocks, hashed, written) = if let Some(prior) = previous
        && (prior.length == length || changed.is_some())
        && sys::fclonefileat(&prior.file, sys::CWD, &base, CloneFlags::NOOWNERCOPY).is_ok()
    {
        let clone = OpenOptions::new().write(true).open(&base)?;
        if prior.length != length {
            clone.set_len(length)?;
        }
        let count = AtomicU64::new(0);
        let reuse = changed
            .as_deref()
            .map(|changed| (prior.blocks.as_slice(), changed));
        let (blocks, hashed) = hash_blocks(&update, length, workers, reuse, |index, hash| {
            if prior.blocks.get(index) != Some(&hash) {
                let mut position = index as u64 * BLOCK_BYTES;
                let size = (length - position).min(BLOCK_BYTES);
                image_range(parts, position, size, |bytes| {
                    clone.write_all_at(bytes, position)?;
                    position += bytes.len() as u64;
                    Ok(())
                })?;
                count.fetch_add(size, Ordering::Relaxed);
            }
            Ok(())
        })?;
        (blocks, hashed, count.into_inner())
    } else {
        std::thread::scope(|scope| {
            let hasher =
                scope.spawn(|| hash_blocks(&update, length, workers - 1, None, |_, _| Ok(())));
            image.write(&base).map_err(io::Error::other)?;
            let (blocks, hashed) = hasher.join().expect("image hash worker panicked")?;
            Ok::<_, io::Error>((blocks, hashed, length))
        })?
    };
    publish(&stage, output, length, layout, (blocks, hashed, written))
}

pub(super) fn patch(patch: ImagePatch<'_>, workers: usize) -> io::Result<Option<WrittenImage>> {
    let previous = LAST
        .lock()
        .expect("JIT image cache poisoned")
        .as_ref()
        .filter(|prior| prior.output == patch.output && prior.digest.as_bytes() == &patch.digest)
        .cloned();
    let Some(prior) = previous else {
        return Ok(None);
    };
    let Some(mut layout) = prior.layout.clone() else {
        return Ok(None);
    };
    if patch.range.is_empty()
        || patch.range.start < patch.prefix.len()
        || patch.range.end > patch.object_count
        || patch.range.len() != patch.revisions.len()
        || layout.len() != 1 + 3 * patch.object_count
        || !patch
            .prefix
            .iter()
            .enumerate()
            .all(|(index, revision)| layout[2 + 3 * index].revision == Some(*revision))
    {
        return Ok(None);
    }
    let parts: Vec<_> = patch.image.parts().skip(1).collect();
    if parts.len() != 3 * patch.range.len() {
        return Ok(None);
    }
    let start = 1 + 3 * patch.range.start;
    let mut changed = vec![false; prior.blocks.len()];
    let mut writes = Vec::new();
    for (index, bytes) in parts.as_chunks::<3>().0.iter().enumerate() {
        let slot = start + 3 * index;
        let previous = &mut layout[slot..slot + 3];
        let mut offset = previous[0].range.start;
        let length: u64 = bytes.iter().map(|bytes| bytes.len() as u64).sum();
        // A different padded size would move every object past this slot.
        // Only replace objects whose complete slots still fit at the same offsets.
        if offset + length != previous[2].range.end
            || bytes[0].len() as u64 != previous[0].range.end - previous[0].range.start
        {
            return Ok(None);
        }
        for (part, (&bytes, old)) in bytes.iter().zip(previous).enumerate() {
            let end = offset + bytes.len() as u64;
            let revision = if part == 1 {
                patch.revisions[index]
            } else {
                Some(ImageObjectRevision::Digest(blake3::hash(bytes).into()))
            };
            let current = Part {
                range: offset..end,
                revision,
            };
            if !bytes.is_empty() && (revision.is_none() || current != *old) {
                let first = (offset / BLOCK_BYTES) as usize;
                let last = end.div_ceil(BLOCK_BYTES) as usize;
                changed[first..last].fill(true);
                writes.push((offset, bytes));
            }
            *old = current;
            offset = end;
        }
    }
    let stage = Stage::beside(patch.output)?;
    let base = stage.0.join("base");
    sys::fclonefileat(&prior.file, sys::CWD, &base, CloneFlags::NOOWNERCOPY)?;
    let file = OpenOptions::new().read(true).write(true).open(base)?;
    let mut written = 0;
    for (offset, bytes) in writes {
        file.write_all_at(bytes, offset)?;
        written += bytes.len() as u64;
    }
    let update = |hash: &mut blake3::Hasher, offset, length| {
        super::hash_file_range(&file, hash, offset, length)
    };
    let (blocks, hashed) = hash_blocks(
        &update,
        prior.length,
        workers,
        Some((&prior.blocks, &changed)),
        |_, _| Ok(()),
    )?;
    drop(file);
    publish(
        &stage,
        patch.output,
        prior.length,
        Some(layout),
        (blocks, hashed, written),
    )
    .map(Some)
}

fn publish(
    stage: &Stage,
    output: &Path,
    length: u64,
    layout: Option<Vec<Part>>,
    (blocks, hashed, written): (Vec<ChainingValue>, u64, u64),
) -> io::Result<WrittenImage> {
    let (left, right) = split(&blocks);
    let digest = hazmat::merge_subtrees_root(&subtree(left), &subtree(right), Mode::Hash);
    // Only the clone is published. The retained inode has no directory
    // entry, so changes to the published executable cannot alter it.
    let base = stage.0.join("base");
    let file = File::open(&base)?;
    let published = stage.0.join("image");
    let retained =
        if sys::fclonefileat(&file, sys::CWD, &published, CloneFlags::NOOWNERCOPY).is_ok() {
            fs::remove_file(base)?;
            fs::rename(published, output)?;
            Some(Arc::new(RetainedImage {
                output: output.to_owned(),
                file,
                length,
                digest,
                blocks,
                layout,
            }))
        } else {
            fs::rename(base, output)?;
            None
        };
    let previous = std::mem::replace(
        &mut *LAST.lock().expect("JIT image cache poisoned"),
        retained,
    );
    drop(previous);
    Ok(WrittenImage {
        digest,
        written,
        hashed,
    })
}

fn hash_blocks(
    update: &super::UpdateRange<'_>,
    length: u64,
    workers: usize,
    reuse: Option<(&[ChainingValue], &[bool])>,
    visit: impl Fn(usize, ChainingValue) -> io::Result<()> + Sync,
) -> io::Result<(Vec<ChainingValue>, u64)> {
    let mut blocks = vec![[0; 32]; length.div_ceil(BLOCK_BYTES) as usize];
    let mut dirty: Vec<_> = blocks
        .iter_mut()
        .enumerate()
        .filter_map(|(index, block)| {
            if let Some((previous, changed)) = reuse
                && !changed[index]
                && let Some(hash) = previous.get(index)
            {
                *block = *hash;
                None
            } else {
                Some((index, block))
            }
        })
        .collect();
    if dirty.is_empty() {
        return Ok((blocks, 0));
    }
    let hashed = dirty
        .iter()
        .map(|(index, _)| (length - *index as u64 * BLOCK_BYTES).min(BLOCK_BYTES))
        .sum();
    let batch_size = dirty.len().div_ceil(workers);
    let hash_batch = |batch: &mut [(usize, &mut ChainingValue)]| {
        for (index, block) in batch {
            let offset = *index as u64 * BLOCK_BYTES;
            let mut hasher = blake3::Hasher::new();
            hasher.set_input_offset(offset);
            update(&mut hasher, offset, (length - offset).min(BLOCK_BYTES))?;
            **block = hasher.finalize_non_root();
            visit(*index, **block)?;
        }
        Ok::<_, io::Error>(())
    };
    std::thread::scope(|scope| {
        let mut batches = dirty.chunks_mut(batch_size);
        let first = batches.next().expect("large image has blocks");
        let helpers: Vec<_> = batches
            .map(|batch| scope.spawn(move || hash_batch(batch)))
            .collect();
        hash_batch(first)?;
        for helper in helpers {
            helper.join().expect("image block worker panicked")?;
        }
        Ok::<_, io::Error>(())
    })?;
    Ok((blocks, hashed))
}

/// Full blocks are equal-sized BLAKE3 subtrees. Only the last can be shorter.
fn split(blocks: &[ChainingValue]) -> (&[ChainingValue], &[ChainingValue]) {
    blocks.split_at(blocks.len().next_power_of_two() / 2)
}

fn subtree(blocks: &[ChainingValue]) -> ChainingValue {
    if let [block] = blocks {
        return *block;
    }
    let (left, right) = split(blocks);
    hazmat::merge_subtrees_non_root(&subtree(left), &subtree(right), Mode::Hash)
}

struct Stage(PathBuf);

impl Stage {
    fn beside(output: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = output.parent().unwrap_or_else(|| Path::new("."));
        loop {
            let count = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".flux-image-{}-{count}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("base"));
        let _ = fs::remove_file(self.0.join("image"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_patch_reuses_verified_blocks_from_private_image() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-image-patch"));
        let path = scratch.path().join("image");
        let mut bytes = vec![7; 4 * BLOCK_BYTES as usize + 43];
        let first = 2 * BLOCK_BYTES as usize;
        let write_image = |bytes: &[u8], middle: usize, verified: bool, padded: bool| {
            let middle = first + middle;
            let objects = [
                flux_codegen::ObjectInput {
                    name: "first",
                    bytes: &bytes[..first],
                },
                flux_codegen::ObjectInput {
                    name: "second",
                    bytes: &bytes[first..middle],
                },
                flux_codegen::ObjectInput {
                    name: "third",
                    bytes: &bytes[middle..],
                },
            ];
            let mut revisions = objects.each_ref().map(|input| {
                Some(ImageObjectRevision::Digest(
                    blake3::hash(input.bytes).into(),
                ))
            });
            if !verified {
                revisions[1] = None;
            }
            let interpreter = Path::new("/bin/fluxc");
            let native = Default::default();
            let image = if padded {
                flux_codegen::jit::Image::padded(&objects, &native, interpreter)
            } else {
                flux_codegen::jit::Image::new(&objects, &native, interpreter)
            }
            .unwrap();
            let parts: Vec<_> = image.parts().collect();
            let expected = parts.concat();
            let result = write(
                &image,
                &parts,
                &path,
                expected.len() as u64,
                3,
                Some(&revisions),
            )
            .unwrap();
            assert_eq!(result.digest, blake3::hash(&expected));
            assert_eq!(fs::read(&path).unwrap(), expected);
            result
        };
        write_image(&bytes, 200, true, false);
        let retained = LAST
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|entry| entry.output == path);
        let old = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        old.write_all_at(&[99], 467).unwrap();
        bytes[first + 79] = 8;
        let result = write_image(&bytes, 200, true, false);
        if retained {
            assert_eq!(result.written, BLOCK_BYTES);
            assert_eq!(result.hashed, BLOCK_BYTES);
            let repeat = write_image(&bytes, 200, true, false);
            assert_eq!(repeat.hashed, 0);
            assert_eq!(repeat.written, 0);
        }
        let mut observed = [0];
        old.read_exact_at(&mut observed, 467).unwrap();
        assert_eq!(observed, [99]);

        bytes[first + 24] = 9;
        write_image(&bytes, 200, false, false);
        // The last payload has the same bytes at a different image offset.
        bytes.insert(first + 12, 17);
        write_image(&bytes, 201, true, false);
        bytes.remove(first + 12);
        write_image(&bytes, 200, true, false);

        if retained {
            let expected = fs::read(&path).unwrap();
            fs::write(&path, b"damaged executable").unwrap();
            restore(&path, blake3::hash(&expected).as_bytes()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), expected);

            write_image(&bytes, 200, true, true);
            bytes.insert(first + 12, 17);
            let grown = write_image(&bytes, 201, true, true);
            assert_eq!(grown.hashed, BLOCK_BYTES);
            assert_eq!(grown.written, BLOCK_BYTES);

            bytes.insert(first + 12, 18);
            let end = first + 202;
            let objects = [
                flux_codegen::ObjectInput {
                    name: "first",
                    bytes: &bytes[..first],
                },
                flux_codegen::ObjectInput {
                    name: "second",
                    bytes: &bytes[first..end],
                },
                flux_codegen::ObjectInput {
                    name: "third",
                    bytes: &bytes[end..],
                },
            ];
            let native = Default::default();
            let interpreter = Path::new("/bin/fluxc");
            let replacement =
                flux_codegen::jit::Image::padded(&objects[1..2], &native, interpreter).unwrap();
            let prefix = [ImageObjectRevision::Digest(
                blake3::hash(objects[0].bytes).into(),
            )];
            let revisions = [Some(ImageObjectRevision::Digest(
                blake3::hash(objects[1].bytes).into(),
            ))];
            let patch_image = |digest| {
                patch(
                    ImagePatch {
                        output: &path,
                        digest,
                        prefix: &prefix,
                        object_count: objects.len(),
                        range: 1..2,
                        image: &replacement,
                        revisions: &revisions,
                    },
                    3,
                )
                .unwrap()
            };
            assert!(patch_image([0; 32]).is_none());
            fs::write(&path, b"damaged executable").unwrap();
            let patched = patch_image(grown.digest.into()).unwrap();
            let expected = flux_codegen::jit::Image::padded(&objects, &native, interpreter)
                .unwrap()
                .parts()
                .collect::<Vec<_>>()
                .concat();
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert_eq!(patched.digest, blake3::hash(&expected));
            assert_eq!(patched.hashed, BLOCK_BYTES);
            assert!(patched.written < BLOCK_BYTES);

            let larger = [19; 4097];
            let incompatible = flux_codegen::jit::Image::padded(
                &[flux_codegen::ObjectInput {
                    name: "second",
                    bytes: &larger,
                }],
                &native,
                interpreter,
            )
            .unwrap();
            let revisions = [Some(ImageObjectRevision::Digest(
                blake3::hash(&larger).into(),
            ))];
            assert!(
                patch(
                    ImagePatch {
                        output: &path,
                        digest: patched.digest.into(),
                        prefix: &prefix,
                        object_count: objects.len(),
                        range: 1..2,
                        image: &incompatible,
                        revisions: &revisions,
                    },
                    3,
                )
                .unwrap()
                .is_none()
            );
            assert_eq!(fs::read(&path).unwrap(), expected);
        }
        LAST.lock().unwrap().take();
    }
}
