//! Fluxlib archive framing and deterministic content identities.

use std::fmt;

use sha2::{Digest, Sha256};

pub mod archive_stream;

const ARCHIVE_MAGIC: &[u8; 8] = b"!<arch>\n";
const META_MAGIC: &[u8; 8] = b"FLUXMETA";
pub const VERSION: u32 = 42;
const MAX_METADATA: usize = 512 * 1024 * 1024;

/// Computes a SHA-256 content identity compatible with HIR's source digests.
pub fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Whether `FLUX_METADATA_TIMINGS` asks for [`time`]'s lines.
pub fn timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FLUX_METADATA_TIMINGS").is_some())
}

/// Opt-in metadata timings include nested work; phases must not be summed.
pub fn time<T>(phase: &str, f: impl FnOnce() -> T) -> T {
    let start = timings_enabled().then(std::time::Instant::now);
    let result = f();
    if let Some(start) = start {
        eprintln!(
            "metadata timing: {phase}: {:.3} ms (inclusive)",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    result
}

/// An invalid or incompatible Fluxlib artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(&'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Error {}

/// A section of the private metadata payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub tag: u32,
    pub bytes: Vec<u8>,
}

/// The complete metadata envelope, independent of process-local IR handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub compiler: [u8; 32],
    pub sections: Vec<Section>,
}

impl Metadata {
    /// Encodes canonical section order, rejecting duplicate or unsupported tags.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let (mut out, sections, length) = self.layout()?;
        out.reserve_exact(length - out.len());
        for section in sections {
            out.extend_from_slice(&section.bytes);
        }
        let checksum = time("metadata checksum write", || digest(&out));
        out.extend_from_slice(&checksum);
        Ok(out)
    }

    fn layout(&self) -> Result<(Vec<u8>, Vec<&Section>, usize), Error> {
        let mut sections: Vec<_> = self.sections.iter().collect();
        sections.sort_by_key(|s| s.tag);
        if sections.len() != 9
            || sections.windows(2).any(|s| s[0].tag == s[1].tag)
            || sections.iter().any(|s| !(1..=9).contains(&s.tag))
        {
            return Err(Error("invalid metadata sections"));
        }
        let mut offset = 8 + 4 + 4 + 32 + 4 + sections.len() * 20;
        let mut out = Vec::new();
        out.extend_from_slice(META_MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&32u32.to_le_bytes());
        out.extend_from_slice(&self.compiler);
        out.extend_from_slice(&(sections.len() as u32).to_le_bytes());
        for section in &sections {
            out.extend_from_slice(&section.tag.to_le_bytes());
            out.extend_from_slice(&(offset as u64).to_le_bytes());
            out.extend_from_slice(&(section.bytes.len() as u64).to_le_bytes());
            offset = offset
                .checked_add(section.bytes.len())
                .ok_or(Error("metadata is too large"))?;
        }
        let length = offset
            .checked_add(32)
            .filter(|&total| total <= MAX_METADATA)
            .ok_or(Error("metadata is too large"))?;
        Ok((out, sections, length))
    }

    /// Checks framing and compiler identity before copying section payloads.
    pub fn decode(bytes: &[u8], compiler: [u8; 32]) -> Result<Self, Error> {
        let index = MetadataIndex::decode(bytes, compiler)?;
        Ok(Self {
            compiler,
            sections: index
                .sections
                .iter()
                .map(|s| Section {
                    tag: s.tag,
                    bytes: bytes[s.bytes.clone()].to_vec(),
                })
                .collect(),
        })
    }
}

#[derive(Debug)]
struct SectionRange {
    tag: u32,
    bytes: std::ops::Range<usize>,
}

/// Checked section ranges, retained with the immutable metadata they describe.
#[derive(Debug)]
pub struct MetadataIndex {
    checksum: [u8; 32],
    sections: Vec<SectionRange>,
}

impl MetadataIndex {
    pub fn section<'a>(&self, bytes: &'a [u8], tag: u32) -> Option<&'a [u8]> {
        self.section_range(tag).map(|range| &bytes[range])
    }

    pub fn checksum(&self) -> [u8; 32] {
        self.checksum
    }

    pub fn section_range(&self, tag: u32) -> Option<std::ops::Range<usize>> {
        self.sections
            .iter()
            .find(|s| s.tag == tag)
            .map(|s| s.bytes.clone())
    }
    pub fn decode(bytes: &[u8], compiler: [u8; 32]) -> Result<Self, Error> {
        if bytes.len() < 84 || bytes.len() > MAX_METADATA || &bytes[..8] != META_MAGIC {
            return Err(Error("invalid flux metadata header"));
        }
        if read_u32(bytes, 8)? != VERSION {
            return Err(Error("unsupported flux metadata version"));
        }
        if read_u32(bytes, 12)? != 32 || bytes[16..48] != compiler {
            return Err(Error(
                "flux compiler identity mismatch; rebuild the artifact",
            ));
        }
        let payload_end = bytes.len() - 32;
        let checksum = time("metadata checksum", || digest(&bytes[..payload_end]));
        if checksum != bytes[payload_end..] {
            return Err(Error(
                "flux metadata checksum mismatch; rebuild the artifact",
            ));
        }
        let bytes = &bytes[..payload_end];
        let count = read_u32(bytes, 48)? as usize;
        if count != 9 {
            return Err(Error("invalid metadata sections"));
        }
        let mut end = 52 + count * 20;
        if end > bytes.len() {
            return Err(Error("truncated metadata directory"));
        }
        let mut sections = Vec::new();
        let mut previous = 0;
        for i in 0..count {
            let at = 52 + i * 20;
            let tag = read_u32(bytes, at)?;
            if tag <= previous || tag > 9 {
                return Err(Error("invalid metadata section tag"));
            }
            previous = tag;
            let start = read_size(bytes, at + 4)?;
            let len = read_size(bytes, at + 12)?;
            if start != end {
                return Err(Error("invalid metadata section range"));
            }
            end = start
                .checked_add(len)
                .ok_or(Error("invalid metadata section range"))?;
            bytes
                .get(start..end)
                .ok_or(Error("truncated metadata section"))?;
            sections.push(SectionRange {
                tag,
                bytes: start..end,
            });
        }
        if end != bytes.len() {
            return Err(Error("trailing metadata bytes"));
        }
        Ok(Self { checksum, sections })
    }
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, Error> {
    let raw = bytes
        .get(at..at + 4)
        .ok_or(Error("truncated metadata integer"))?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}
fn read_size(bytes: &[u8], at: usize) -> Result<usize, Error> {
    let raw: [u8; 8] = bytes
        .get(at..at + 8)
        .ok_or(Error("truncated metadata integer"))?
        .try_into()
        .map_err(|_| Error("invalid metadata integer"))?;
    usize::try_from(u64::from_le_bytes(raw)).map_err(|_| Error("metadata integer is too large"))
}

/// A metadata-only or linkable Fluxlib archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub metadata: Vec<u8>,
    pub object: Option<Vec<u8>>,
}

impl Archive {
    /// Writes a regular ar archive with deterministic headers and short names.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = ARCHIVE_MAGIC.to_vec();
        member(&mut out, "flux.meta/", &self.metadata)?;
        if let Some(object) = &self.object {
            member(&mut out, "flux.o/", object)?;
        }
        Ok(out)
    }

    /// Installs the archive without allocating a combined copy of its members.
    pub fn write_atomic(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;

        replace_file(path, true, |file| {
            file.write_all(ARCHIVE_MAGIC)?;
            let members = std::iter::once(("flux.meta/", self.metadata.as_slice()))
                .chain(self.object.as_deref().map(|bytes| ("flux.o/", bytes)));
            for (name, bytes) in members {
                let header = member_header(name, bytes.len()).map_err(std::io::Error::other)?;
                file.write_all(header.as_bytes())?;
                file.write_all(bytes)?;
                if !bytes.len().is_multiple_of(2) {
                    file.write_all(b"\n")?;
                }
            }
            Ok(())
        })
    }

    /// Reads exactly one metadata member and at most one native object.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let index = ArchiveIndex::decode(bytes)?;
        Ok(Self {
            metadata: index.metadata(bytes).to_vec(),
            object: index.object(bytes).map(<[u8]>::to_vec),
        })
    }
}

/// The bytes one thread reads of a large member.
const PARALLEL_READ_CHUNK: usize = 8 * 1024 * 1024;
/// Copying from the page cache stops scaling after a few threads.
const MAX_READ_THREADS: usize = 4;

/// Fills `bytes` from `offset` with a few threads. Every request reads the
/// 49 MB built-in suite before anything else can start: one thread takes
/// 4.5 ms from the page cache, four take 2.5 ms.
fn read_parallel(file: &std::fs::File, offset: u64, bytes: &mut [u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let threads = (bytes.len() / PARALLEL_READ_CHUNK).clamp(1, MAX_READ_THREADS);
    let chunk = bytes.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let mut chunks = bytes.chunks_mut(chunk).enumerate();
        let (_, first) = chunks.next().expect("a large member has bytes");
        let helpers: Vec<_> = chunks
            .map(|(index, part)| {
                let start = offset + (index * chunk) as u64;
                let read = move || file.read_exact_at(part, start);
                std::thread::Builder::new().spawn_scoped(scope, read)
            })
            .collect();
        let mut result = file.read_exact_at(first, offset);
        for helper in helpers {
            let helper = match helper {
                Ok(helper) => helper.join().expect("archive reader panicked"),
                Err(error) => Err(error),
            };
            result = result.and(helper);
        }
        result
    })
}

/// Checked archive ranges; payloads stay in the caller's byte buffer.
#[derive(Debug)]
pub struct ArchiveIndex {
    metadata: std::ops::Range<usize>,
    object: Option<std::ops::Range<usize>>,
}

impl ArchiveIndex {
    pub fn metadata_start(&self) -> usize {
        self.metadata.start
    }

    pub fn metadata_range(&self) -> std::ops::Range<usize> {
        self.metadata.clone()
    }

    pub fn object_range(&self) -> Option<&std::ops::Range<usize>> {
        self.object.as_ref()
    }

    pub fn metadata<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.metadata.clone()]
    }

    pub fn object<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        self.object.as_ref().map(|range| &bytes[range.clone()])
    }

    pub fn has_object(&self) -> bool {
        self.object.is_some()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        Self::read_framing(bytes.len(), |offset, out| {
            let end = offset
                .checked_add(out.len())
                .ok_or(Error("invalid archive offset"))?;
            out.copy_from_slice(bytes.get(offset..end).ok_or(Error("truncated archive"))?);
            Ok(())
        })
    }

    /// Reads only archive framing and the metadata member from a file.
    pub fn read_metadata(file: &mut std::fs::File, length: u64) -> Result<(Self, Vec<u8>), Error> {
        let archive = Self::read_file_framing(file, length)?;
        let metadata = Self::read_member(file, &archive.metadata)
            .map_err(|_| Error("cannot read fluxlib metadata"))?;
        Ok((archive, metadata))
    }

    /// Reads only archive framing and the object member from a file.
    pub fn read_object(file: &mut std::fs::File, length: u64) -> Result<Option<Vec<u8>>, Error> {
        Self::read_file_framing(file, length)?
            .object
            .map(|range| {
                Self::read_member(file, &range).map_err(|_| Error("cannot read fluxlib objects"))
            })
            .transpose()
    }

    /// Reads only archive framing from a file.
    pub fn read_file_framing(file: &mut std::fs::File, length: u64) -> Result<Self, Error> {
        use std::io::{Read, Seek, SeekFrom};
        let length = usize::try_from(length).map_err(|_| Error("invalid archive size"))?;
        Self::read_framing(length, |offset, out| {
            file.seek(SeekFrom::Start(offset as u64))
                .and_then(|_| file.read_exact(out))
                .map_err(|_| Error("cannot read fluxlib archive framing"))
        })
    }

    pub fn read_member(
        file: &mut std::fs::File,
        range: &std::ops::Range<usize>,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut bytes = vec![0; range.len()];
        if bytes.len() >= 2 * PARALLEL_READ_CHUNK {
            read_parallel(file, range.start as u64, &mut bytes)?;
            file.seek(SeekFrom::Start(range.end as u64))?;
            return Ok(bytes);
        }
        file.seek(SeekFrom::Start(range.start as u64))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Hashes the native object member without allocating a buffer for it.
    pub fn object_digest(&self, file: &mut std::fs::File) -> std::io::Result<Option<[u8; 32]>> {
        use std::io::{Read, Seek, SeekFrom};

        let Some(range) = &self.object else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(range.start as u64))?;
        let mut remaining = range.len();
        let mut hasher = Sha256::new();
        let mut buffer = [0; 128 * 1024];
        while remaining != 0 {
            let count = remaining.min(buffer.len());
            file.read_exact(&mut buffer[..count])?;
            hasher.update(&buffer[..count]);
            remaining -= count;
        }
        Ok(Some(hasher.finalize().into()))
    }

    fn read_framing(
        length: usize,
        read: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let mut metadata = None;
        let mut object = None;
        Self::visit_members(0, length, read, |name, range| {
            match name {
                "flux.meta/" if metadata.is_none() => {
                    if range.len() > MAX_METADATA {
                        return Err(Error("metadata is too large"));
                    }
                    metadata = Some(range);
                }
                "flux.o/" if object.is_none() => object = Some(range),
                _ => return Err(Error("unsupported or duplicate fluxlib member")),
            }
            Ok(())
        })?;
        Ok(Self {
            metadata: metadata.ok_or(Error("missing flux metadata"))?,
            object,
        })
    }

    /// Locate the units of a previous split build, packed at `archive` in the
    /// file, without reading their bodies.
    pub fn unit_ranges(
        file: &mut std::fs::File,
        archive: std::ops::Range<usize>,
        count: usize,
    ) -> Option<Vec<std::ops::Range<usize>>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut ranges = Vec::with_capacity(count);
        Self::visit_members(
            archive.start,
            archive.end,
            |offset, out| {
                file.seek(SeekFrom::Start(offset as u64))
                    .and_then(|_| file.read_exact(out))
                    .map_err(|_| Error("cannot read unit archive framing"))
            },
            |name, range| {
                if name != "unit.o/" || ranges.len() == count {
                    return Err(Error("unexpected unit archive member"));
                }
                ranges.push(range);
                Ok(())
            },
        )
        .ok()?;
        (ranges.len() == count).then_some(ranges)
    }

    fn visit_members(
        prefix: usize,
        length: usize,
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
        mut visit: impl FnMut(&str, std::ops::Range<usize>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut magic = [0; 8];
        if length.saturating_sub(prefix) < magic.len() {
            return Err(Error("invalid fluxlib archive"));
        }
        read(prefix, &mut magic)?;
        if &magic != ARCHIVE_MAGIC {
            return Err(Error("invalid fluxlib archive"));
        }
        let mut at = prefix + magic.len();
        while at < length {
            let mut header = [0; 60];
            let start = at
                .checked_add(header.len())
                .filter(|&start| start <= length)
                .ok_or(Error("truncated archive header"))?;
            read(at, &mut header)?;
            if &header[58..] != b"`\n" {
                return Err(Error("invalid archive header"));
            }
            let name = std::str::from_utf8(&header[..16])
                .map_err(|_| Error("invalid archive name"))?
                .trim_end();
            let size: usize = std::str::from_utf8(&header[48..58])
                .map_err(|_| Error("invalid archive size"))?
                .trim()
                .parse()
                .map_err(|_| Error("invalid archive size"))?;
            let end = start
                .checked_add(size)
                .ok_or(Error("invalid archive size"))?;
            if end > length {
                return Err(Error("truncated archive member"));
            }
            visit(name, start..end)?;
            at = end;
            if !size.is_multiple_of(2) {
                let mut padding = [0];
                if at == length {
                    return Err(Error("invalid archive padding"));
                }
                read(at, &mut padding)?;
                if padding[0] != b'\n' {
                    return Err(Error("invalid archive padding"));
                }
                at += 1;
            }
        }
        Ok(())
    }
}

/// Packs a library's native code into its archive's object member: one
/// object as it is, or the objects of its backend units as a nested ar
/// archive, which no object format begins with.
pub fn pack_objects(objects: Vec<Vec<u8>>) -> Result<Vec<u8>, Error> {
    pack_objects_after(&[], objects)
}

/// Reserve space for the cache header without copying the packed payload.
pub fn pack_objects_after(prefix: &[u8], mut objects: Vec<Vec<u8>>) -> Result<Vec<u8>, Error> {
    if objects.len() == 1 {
        let object = objects.pop().expect("one object");
        return Ok(if prefix.is_empty() {
            object
        } else {
            [prefix, &object].concat()
        });
    }
    let length = objects
        .iter()
        .map(|object| 60 + object.len() + object.len() % 2)
        .sum::<usize>();
    let mut out = Vec::with_capacity(prefix.len() + ARCHIVE_MAGIC.len() + length);
    out.extend_from_slice(prefix);
    out.extend_from_slice(ARCHIVE_MAGIC);
    for object in objects {
        member(&mut out, "unit.o/", &object)?;
    }
    Ok(out)
}

/// The objects in an object member written by [`pack_objects`].
pub fn unpack_objects(payload: &[u8]) -> Result<Vec<&[u8]>, Error> {
    let Some(mut rest) = payload.strip_prefix(ARCHIVE_MAGIC.as_slice()) else {
        return Ok(vec![payload]);
    };
    let mut objects = Vec::new();
    while !rest.is_empty() {
        let header = rest.get(..60).ok_or(Error("truncated archive header"))?;
        if &header[58..] != b"`\n" || header[..16].trim_ascii_end() != b"unit.o/" {
            return Err(Error("invalid object archive member"));
        }
        let size: usize = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|size| size.trim().parse().ok())
            .ok_or(Error("invalid archive size"))?;
        let padded = size + size % 2;
        let body = rest
            .get(60..60 + padded)
            .ok_or(Error("truncated archive member"))?;
        objects.push(&body[..size]);
        rest = &rest[60 + padded..];
    }
    Ok(objects)
}

fn member(out: &mut Vec<u8>, name: &str, bytes: &[u8]) -> Result<(), Error> {
    let header = member_header(name, bytes.len())?;
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(bytes);
    if !bytes.len().is_multiple_of(2) {
        out.push(b'\n');
    }
    Ok(())
}

fn member_header(name: &str, len: usize) -> Result<String, Error> {
    if len > 9_999_999_999 {
        return Err(Error("archive member is too large"));
    }
    Ok(format!(
        "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        0, 0, 0, "100644", len
    ))
}

static COMPILER_ID: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();

/// Identifies this compiler executable, including its linked backend and embedded libraries.
/// An unreadable executable disables artifact creation/loading rather than guessing identity.
pub fn compiler_identity() -> Result<[u8; 32], String> {
    if let Some(id) = COMPILER_ID.get() {
        return Ok(*id);
    }
    let path =
        std::env::current_exe().map_err(|e| format!("cannot identify flux compiler: {e}"))?;
    let id = time("compiler executable fingerprint", || {
        use std::io::BufRead;

        let error = |e| format!("cannot fingerprint {}: {e}", path.display());
        let file = std::fs::File::open(&path).map_err(error)?;
        let mut reader = std::io::BufReader::with_capacity(128 * 1024, file);
        let mut hash = Sha256::new();
        loop {
            let bytes = reader.fill_buf().map_err(error)?;
            if bytes.is_empty() {
                break;
            }
            hash.update(bytes);
            let consumed = bytes.len();
            reader.consume(consumed);
        }
        Ok::<[u8; 32], String>(hash.finalize().into())
    })?;
    Ok(*COMPILER_ID.get_or_init(|| id))
}

/// Whether [`compiler_identity`] answers without reading the executable.
pub fn compiler_is_identified() -> bool {
    COMPILER_ID.get().is_some()
}

pub fn checked_compiler_identity(hash: [u8; 32]) -> Result<(), String> {
    if *COMPILER_ID.get_or_init(|| hash) != hash {
        return Err("compiler identity changed within one process".into());
    }
    Ok(())
}

/// Replaces an artifact only after its complete contents have been written.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    replace_file(path, true, |file| file.write_all(bytes))
}

/// Publishes a disposable record. An interrupted write is a cache miss.
pub fn write_cache(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    replace_file(path, false, |file| file.write_all(bytes))
}

/// Managed check outputs are regenerable. On Apple platforms, sync the
/// file before renaming it without flushing the whole device per crate.
pub fn write_check_cache(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if !use_check_cache_sync() {
        return write_atomic(path, bytes);
    }
    replace_file(path, false, |file| {
        file.write_all(bytes)?;
        time("check cache file sync", || {
            rustix::io::retry_on_intr(|| rustix::fs::fsync(&*file))
        })?;
        Ok(())
    })
}

/// Whether [`write_check_cache`] differs from [`write_atomic`].
pub fn use_check_cache_sync() -> bool {
    cfg!(target_vendor = "apple")
        && crate::env::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_SYNC_CHECK_CACHE").is_some()
}

/// Uses ordinary file synchronization for regenerable staged dependencies.
pub fn use_standard_build_cache_sync() -> bool {
    cfg!(target_vendor = "apple")
        && crate::env::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_SYNC_BUILD_CACHE").is_some()
}

/// Puts the contents of `file` on the device before any later write.
///
/// A power loss can then undo the rename that publishes an artifact or the
/// record that calls it fresh, but it cannot keep either of them and lose the
/// contents. Apple's `fsync` does not order writes. Its full flush does, and
/// also waits for the whole device, which takes four times as long as the
/// barrier used here.
pub(crate) fn sync_before_later_writes(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use nix::fcntl::{FcntlArg, fcntl};
        if fcntl(file, FcntlArg::F_BARRIERFSYNC).is_ok() {
            return Ok(());
        }
        // Not every file system has the barrier.
    }
    file.sync_all()
}

fn replace_file(
    path: &std::path::Path,
    durable: bool,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let (temporary, mut file) = loop {
        let name = format!(
            ".flux-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let temporary = parent.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let guard = Remove(temporary);
    time("artifact write", || write(&mut file))?;
    if durable {
        time("artifact sync", || sync_before_later_writes(&file))?;
    }
    drop(file);
    std::fs::rename(&guard.0, path)
}

/// A bounded in-memory cache that evicts the least-recently-used quartile
/// when inserting past capacity, keeping long-lived daemon memory bounded.
pub struct BoundedCache<K, V> {
    entries: std::collections::BTreeMap<K, (u64, V)>,
    clock: u64,
    capacity: usize,
}

impl<K: Ord, V> BoundedCache<K, V> {
    pub const fn new(capacity: usize) -> Self {
        Self {
            entries: std::collections::BTreeMap::new(),
            clock: 0,
            capacity,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    pub fn get<Q: ?Sized + Ord>(&mut self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
    {
        let tick = self.tick();
        self.entries.get_mut(key).map(|(used, value)| {
            *used = tick;
            &*value
        })
    }

    pub fn insert(&mut self, key: K, value: V) {
        let tick = self.tick();
        if let Some(entry) = self.entries.get_mut(&key) {
            *entry = (tick, value);
            return;
        }
        self.evict_if_full();
        self.entries.insert(key, (tick, value));
    }

    pub fn get_or_insert_with(&mut self, key: K, default: impl FnOnce() -> V) -> &V {
        let tick = self.tick();
        if self.entries.contains_key(&key) {
            let entry = self.entries.get_mut(&key).expect("checked present");
            entry.0 = tick;
            return &entry.1;
        }
        self.evict_if_full();
        let entry = self.entries.entry(key).or_insert_with(|| (tick, default()));
        &entry.1
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.clock = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    fn evict_if_full(&mut self) {
        if self.capacity == 0 || self.entries.len() < self.capacity {
            return;
        }
        let evict = (self.entries.len() / 4).max(1);
        let mut ticks: Vec<u64> = self.entries.values().map(|(used, _)| *used).collect();
        let (_, &mut cutoff, _) = ticks.select_nth_unstable(evict - 1);
        self.entries.retain(|_, (used, _)| *used > cutoff);
    }
}

pub mod executable;
pub mod freshness;
pub mod observation;

#[cfg(test)]
mod tests {
    #[test]
    fn streamed_archive_matches_buffered_encoding() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-archive"));
        let path = scratch.path().join("library.flib");
        for (metadata, object) in [
            (vec![1, 2], None),
            (vec![1, 2, 3], Some(vec![4, 5])),
            (vec![1, 2], Some(vec![3])),
        ] {
            let archive = super::Archive { metadata, object };
            archive.write_atomic(&path).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), archive.encode().unwrap());
            let mut file = std::fs::File::open(&path).unwrap();
            let length = file.metadata().unwrap().len();
            assert_eq!(
                super::ArchiveIndex::read_object(&mut file, length).unwrap(),
                archive.object
            );
        }
    }

    #[test]
    fn a_large_member_reads_the_same_with_several_threads() {
        use std::io::Seek;
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-large-member"));
        let path = scratch.path().join("large.flib");
        let bytes: Vec<u8> = (0..5 * super::PARALLEL_READ_CHUNK + 7)
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let range = 3..bytes.len() - 2;
        let read = super::ArchiveIndex::read_member(&mut file, &range).unwrap();
        assert!(read == bytes[range.clone()]);
        // The file is left where a sequential read would leave it.
        assert_eq!(file.stream_position().unwrap(), range.end as u64);
    }

    #[test]
    fn packed_objects_unpack_in_order() {
        let one = vec![b"\xcf\xfa\xed\xfe one".to_vec()];
        assert_eq!(super::pack_objects(one.clone()).unwrap(), one[0]);
        assert_eq!(super::unpack_objects(&one[0]).unwrap(), vec![&one[0][..]]);
        // Odd sizes are padded inside the archive and trimmed when unpacked.
        let several = vec![b"odd".to_vec(), b"even".to_vec(), Vec::new()];
        let packed = super::pack_objects(several.clone()).unwrap();
        for objects in [one, several.clone()] {
            let entry = super::pack_objects_after(&[42; 64], objects.clone()).unwrap();
            assert_eq!(entry[..64], [42; 64]);
            assert_eq!(entry[64..], super::pack_objects(objects).unwrap());
        }
        assert!(packed.starts_with(super::ARCHIVE_MAGIC));
        let unpacked: Vec<Vec<u8>> = super::unpack_objects(&packed)
            .unwrap()
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        assert_eq!(unpacked, several);
        assert!(super::unpack_objects(&packed[..packed.len() - 5]).is_err());
    }

    #[test]
    fn content_digests_match_hir_source_digests() {
        let bytes: Vec<_> = (0..=255).collect();
        for len in 0..=bytes.len() {
            assert_eq!(
                super::digest(&bytes[..len]),
                flux_hir::flib::digest(&bytes[..len])
            );
        }
    }

    #[test]
    fn bounded_cache_evicts_cold_entries_and_retains_hot_entries() {
        let mut cache = super::BoundedCache::new(8);
        for key in 0..8 {
            cache.insert(key, key * 10);
        }
        // Touch key 0 so it is newer than keys 1..4.
        assert_eq!(cache.get(&0), Some(&0));
        cache.insert(8, 80);
        assert!(cache.len() <= 8);
        assert_eq!(cache.get(&0), Some(&0), "hot entry must survive eviction");
        assert_eq!(cache.get(&8), Some(&80));
        // Inserting many more entries never exceeds capacity.
        for key in 9..100 {
            cache.insert(key, key * 10);
            assert!(cache.len() <= 8);
        }
    }

    #[test]
    fn write_atomic_replaces_file_without_leaving_temp_files() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-atomic-test"));
        let target = scratch.path().join("state.json");
        super::write_atomic(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        super::write_atomic(&target, b"second-content").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second-content");
        let entries: Vec<_> = std::fs::read_dir(scratch.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("state.json")]);
    }
}
