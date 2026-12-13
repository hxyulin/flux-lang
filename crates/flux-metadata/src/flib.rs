//! Fluxlib archive framing and deterministic content identities.

use std::fmt;

use sha2::{Digest, Sha256};

const ARCHIVE_MAGIC: &[u8; 8] = b"!<arch>\n";
const META_MAGIC: &[u8; 8] = b"FLUXMETA";
pub const VERSION: u32 = 41;
const MAX_METADATA: usize = 512 * 1024 * 1024;

/// Computes a SHA-256 content identity compatible with HIR's source digests.
pub fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Opt-in metadata timings include nested work; phases must not be summed.
pub fn time<T>(phase: &str, f: impl FnOnce() -> T) -> T {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| std::env::var_os("FLUX_METADATA_TIMINGS").is_some());
    let start = enabled.then(std::time::Instant::now);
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
        if offset
            .checked_add(32)
            .is_none_or(|total| total > MAX_METADATA)
        {
            return Err(Error("metadata is too large"));
        }
        for section in sections {
            out.extend_from_slice(&section.bytes);
        }
        let checksum = time("metadata checksum write", || digest(&out));
        out.extend_from_slice(&checksum);
        Ok(out)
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
    sections: Vec<SectionRange>,
}

impl MetadataIndex {
    pub fn section<'a>(&self, bytes: &'a [u8], tag: u32) -> Option<&'a [u8]> {
        self.sections
            .iter()
            .find(|s| s.tag == tag)
            .map(|s| &bytes[s.bytes.clone()])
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
        if time("metadata checksum", || digest(&bytes[..payload_end])) != bytes[payload_end..] {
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
        Ok(Self { sections })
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

    /// Reads exactly one metadata member and at most one native object.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let index = ArchiveIndex::decode(bytes)?;
        Ok(Self {
            metadata: index.metadata(bytes).to_vec(),
            object: index.object(bytes).map(<[u8]>::to_vec),
        })
    }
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
        use std::io::{Read, Seek, SeekFrom};
        let length = usize::try_from(length).map_err(|_| Error("invalid archive size"))?;
        let archive = Self::read_framing(length, |offset, out| {
            file.seek(SeekFrom::Start(offset as u64))
                .and_then(|_| file.read_exact(out))
                .map_err(|_| Error("cannot read fluxlib archive framing"))
        })?;
        let mut metadata = vec![0; archive.metadata.len()];
        file.seek(SeekFrom::Start(archive.metadata.start as u64))
            .and_then(|_| file.read_exact(&mut metadata))
            .map_err(|_| Error("cannot read fluxlib metadata"))?;
        Ok((archive, metadata))
    }

    fn read_framing(
        length: usize,
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let mut magic = [0; 8];
        if length < magic.len() {
            return Err(Error("invalid fluxlib archive"));
        }
        read(0, &mut magic)?;
        if &magic != ARCHIVE_MAGIC {
            return Err(Error("invalid fluxlib archive"));
        }
        let mut at: usize = 8;
        let mut metadata = None;
        let mut object = None;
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
            match name {
                "flux.meta/" if metadata.is_none() => {
                    if size > MAX_METADATA {
                        return Err(Error("metadata is too large"));
                    }
                    metadata = Some(start..end);
                }
                "flux.o/" if object.is_none() => object = Some(start..end),
                _ => return Err(Error("unsupported or duplicate fluxlib member")),
            }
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
        Ok(Self {
            metadata: metadata.ok_or(Error("missing flux metadata"))?,
            object,
        })
    }
}

/// Packs a library's native code into its archive's object member: one
/// object as it is, or the objects of its backend units as a nested ar
/// archive, which no object format begins with.
pub fn pack_objects(mut objects: Vec<Vec<u8>>) -> Result<Vec<u8>, Error> {
    if objects.len() == 1 {
        return Ok(objects.pop().expect("one object"));
    }
    let mut out = ARCHIVE_MAGIC.to_vec();
    for object in &objects {
        member(&mut out, "unit.o/", object)?;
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
    if bytes.len() > 9_999_999_999 {
        return Err(Error("archive member is too large"));
    }
    let header = format!(
        "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        0,
        0,
        0,
        "100644",
        bytes.len()
    );
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(bytes);
    if !bytes.len().is_multiple_of(2) {
        out.push(b'\n');
    }
    Ok(())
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
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("cannot fingerprint {}: {e}", path.display()))?;
        Ok::<_, String>(digest(&bytes))
    })?;
    Ok(*COMPILER_ID.get_or_init(|| id))
}

pub fn checked_compiler_identity(hash: [u8; 32]) -> Result<(), String> {
    if *COMPILER_ID.get_or_init(|| hash) != hash {
        return Err("compiler identity changed within one process".into());
    }
    Ok(())
}

/// Replaces an artifact only after its complete contents have been written.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_file(path, bytes, true)
}

/// Publishes a disposable record. An interrupted write is a cache miss.
pub fn write_cache(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_file(path, bytes, false)
}

fn replace_file(path: &std::path::Path, bytes: &[u8], durable: bool) -> std::io::Result<()> {
    use std::io::Write;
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
    file.write_all(bytes)?;
    if durable {
        file.sync_all()?;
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
        let (_, &mut cutoff, _) = ticks.select_nth_unstable(evict);
        self.entries.retain(|_, (used, _)| *used >= cutoff);
        while self.entries.len() >= self.capacity {
            self.entries.pop_first();
        }
    }
}

pub mod executable;
pub mod freshness;

#[cfg(test)]
mod tests {
    #[test]
    fn packed_objects_unpack_in_order() {
        let one = vec![b"\xcf\xfa\xed\xfe one".to_vec()];
        assert_eq!(super::pack_objects(one.clone()).unwrap(), one[0]);
        assert_eq!(super::unpack_objects(&one[0]).unwrap(), vec![&one[0][..]]);
        // Odd sizes are padded inside the archive and trimmed when unpacked.
        let several = vec![b"odd".to_vec(), b"even".to_vec(), Vec::new()];
        let packed = super::pack_objects(several.clone()).unwrap();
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
        let dir = std::env::temp_dir().join(format!("flux-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("state.json");
        super::write_atomic(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        super::write_atomic(&target, b"second-content").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second-content");
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("state.json")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
