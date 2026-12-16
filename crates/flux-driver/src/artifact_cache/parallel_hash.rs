//! Hashes artifact bytes in parallel using the standard BLAKE3 tree.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use blake3::hazmat::{self, ChainingValue, HasherExt, Mode};

use super::Stamp;

#[cfg(target_os = "macos")]
mod cloned_image;

#[cfg(target_os = "macos")]
pub(super) fn clear_cache() {
    cloned_image::clear_cache();
}

#[cfg(target_os = "macos")]
pub(super) fn restore_image(output: &std::path::Path, digest: &[u8; 32]) -> bool {
    cloned_image::enabled() && cloned_image::restore(output, digest).is_ok()
}

#[cfg(target_os = "macos")]
pub(super) fn patch_image(
    patch: super::ImagePatch<'_>,
    workers: usize,
    timings: bool,
) -> Option<[u8; 32]> {
    let result = cloned_image::patch(patch, workers).ok()??;
    if timings {
        eprintln!(
            "sparse JIT relink wrote {} bytes and hashed {} bytes",
            result.written, result.hashed,
        );
    }
    Some(result.digest.into())
}

/// BLAKE3 hashes about 2 MiB in the time that starting a few threads takes.
const MIN_BYTES: u64 = 2 << 20;
const BUFFER_BYTES: usize = 1 << 20;

pub(super) fn try_hash(file: &File, workers: usize) -> io::Result<Option<blake3::Hash>> {
    if workers == 1 {
        return Ok(None);
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() < MIN_BYTES {
        return Ok(None);
    }
    let digest = hash(file, metadata.len(), workers)?;
    if Stamp::of(&file.metadata()?) != Stamp::of(&metadata) {
        return Err(io::Error::other("file changed while reading"));
    }
    Ok(Some(digest))
}

fn hash(file: &File, length: u64, workers: usize) -> io::Result<blake3::Hash> {
    let update =
        |hash: &mut blake3::Hasher, offset, length| hash_file_range(file, hash, offset, length);
    hash_ranges(&update, length, workers)
}

pub(super) fn write_image(
    image: &flux_codegen::jit::Image<'_>,
    output: &std::path::Path,
    workers: usize,
    _timings: bool,
    _revisions: Option<&[Option<super::ImageObjectRevision>]>,
) -> Result<Option<[u8; 32]>, String> {
    let parts: Vec<_> = image.parts().collect();
    let length = parts.iter().map(|part| part.len() as u64).sum();
    if workers < 2 || length < MIN_BYTES {
        image.write(output)?;
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if cloned_image::enabled()
        && let Ok(result) = cloned_image::write(image, &parts, output, length, workers, _revisions)
    {
        if _timings && result.written < length {
            eprintln!(
                "JIT image cloned, wrote {} of {length} bytes",
                result.written
            );
        }
        if _timings && result.hashed < length {
            eprintln!("JIT image hashed {} of {length} bytes", result.hashed);
        }
        return Ok(Some(result.digest.into()));
    }
    let update = |hash: &mut blake3::Hasher, offset, length| {
        image_range(&parts, offset, length, |bytes| {
            hash.update(bytes);
            Ok(())
        })
    };
    std::thread::scope(|scope| {
        let hasher = std::thread::Builder::new()
            .spawn_scoped(scope, || hash_ranges(&update, length, workers - 1));
        image.write(output)?;
        let Ok(hasher) = hasher else {
            return Ok(None);
        };
        hasher
            .join()
            .expect("image hash worker panicked")
            .map(|digest| Some(digest.into()))
            .map_err(|error| format!("cannot hash {}: {error}", output.display()))
    })
}

fn image_range(
    parts: &[&[u8]],
    mut offset: u64,
    mut length: u64,
    mut visit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    for part in parts {
        let size = part.len() as u64;
        if offset >= size {
            offset -= size;
            continue;
        }
        let count = (size - offset).min(length);
        visit(&part[offset as usize..(offset + count) as usize])?;
        length -= count;
        if length == 0 {
            break;
        }
        offset = 0;
    }
    Ok(())
}

type UpdateRange<'a> = dyn Fn(&mut blake3::Hasher, u64, u64) -> io::Result<()> + Sync + 'a;

fn hash_ranges(update: &UpdateRange<'_>, length: u64, workers: usize) -> io::Result<blake3::Hash> {
    let (left, right) = children(update, 0, length, workers)?;
    Ok(hazmat::merge_subtrees_root(&left, &right, Mode::Hash))
}

fn children(
    update: &UpdateRange<'_>,
    offset: u64,
    length: u64,
    workers: usize,
) -> io::Result<(ChainingValue, ChainingValue)> {
    let left_len = hazmat::left_subtree_len(length);
    let right_len = length - left_len;
    let left = |workers| subtree(update, offset, left_len, workers);
    let right = |workers| subtree(update, offset + left_len, right_len, workers);
    if workers < 2 {
        return Ok((left(1)?, right(1)?));
    }
    let left_workers = workers.div_ceil(2);
    let right_workers = workers / 2;
    std::thread::scope(|scope| {
        match std::thread::Builder::new().spawn_scoped(scope, || left(left_workers)) {
            Ok(helper) => {
                let right = right(right_workers);
                Ok((
                    helper.join().expect("artifact hash worker panicked")?,
                    right?,
                ))
            }
            Err(_) => Ok((left(1)?, right(1)?)),
        }
    })
}

fn subtree(
    update: &UpdateRange<'_>,
    offset: u64,
    length: u64,
    workers: usize,
) -> io::Result<ChainingValue> {
    if workers > 1 && length >= MIN_BYTES {
        let (left, right) = children(update, offset, length, workers)?;
        return Ok(hazmat::merge_subtrees_non_root(&left, &right, Mode::Hash));
    }
    let mut hash = blake3::Hasher::new();
    hash.set_input_offset(offset);
    update(&mut hash, offset, length)?;
    Ok(hash.finalize_non_root())
}

fn hash_file_range(
    file: &File,
    hash: &mut blake3::Hasher,
    offset: u64,
    length: u64,
) -> io::Result<()> {
    let mut buffer = vec![0; length.min(BUFFER_BYTES as u64) as usize];
    let mut read = 0;
    while read < length {
        let count = (length - read).min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..count];
        file.read_exact_at(bytes, offset + read)?;
        hash.update(bytes);
        read += count as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn hashing_file_ranges_matches_streaming_blake3() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-image-hash"));
        let path = scratch.path().join("image");
        let mut bytes = vec![0; 2 * MIN_BYTES as usize + 347];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (index as u32).wrapping_mul(0x6963_a13b).rotate_right(11) as u8;
        }
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(path).unwrap();
        for length in [MIN_BYTES - 1, MIN_BYTES, 2 * MIN_BYTES, bytes.len() as u64] {
            let expected = blake3::hash(&bytes[..length as usize]);
            for workers in [2, 3, 4] {
                assert_eq!(hash(&file, length, workers).unwrap(), expected);
            }
        }
    }

    #[test]
    fn hashing_image_parts_matches_published_file() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-image-parts"));
        let path = scratch.path().join("image");
        let bytes = vec![42; MIN_BYTES as usize + 117];
        let objects = [
            flux_codegen::ObjectInput {
                name: "first",
                bytes: &bytes[..793],
            },
            flux_codegen::ObjectInput {
                name: "empty",
                bytes: &[],
            },
            flux_codegen::ObjectInput {
                name: "last",
                bytes: &bytes[793..],
            },
        ];
        let image = flux_codegen::jit::Image::new(
            &objects,
            &Default::default(),
            std::path::Path::new("/bin/fluxc"),
        )
        .unwrap();
        let digest = write_image(&image, &path, 4, false, None).unwrap().unwrap();
        assert_eq!(
            blake3::hash(&std::fs::read(path).unwrap()).as_bytes(),
            &digest
        );
    }
}
