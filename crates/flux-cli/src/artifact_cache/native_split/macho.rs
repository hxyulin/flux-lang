use std::collections::{BTreeMap, BTreeSet};

const ENTRY: &[u8] = b"_main";
const SPLIT_ENTRY: &[u8] = b"_fent";
const PRIVATE: u8 = 0x10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Interface {
    pub(super) bridge: Option<(String, [u8; 32])>,
    exports: BTreeMap<String, (u8, u16)>,
    imports: BTreeMap<String, BTreeSet<u16>>,
    dependency: Option<Dependency>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Dependency {
    index: usize,
    definitions: BTreeMap<String, (u8, u16)>,
}

/// Walk external nlist entries of a little-endian arm64 Mach-O file.
fn symbols(
    bytes: &[u8],
    file_type: u32,
    mut visit: impl FnMut(Symbol<'_>) -> Option<()>,
) -> Option<()> {
    fn word(bytes: &[u8], at: usize) -> Option<usize> {
        let value = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_le_bytes(value) as usize)
    }
    if word(bytes, 0)? != 0xfeedfacf
        || word(bytes, 4)? != 0x0100000c
        || word(bytes, 12)? != file_type as usize
    {
        return None;
    }
    let mut at: usize = 32;
    for _ in 0..word(bytes, 16)? {
        let kind = word(bytes, at)?;
        let end = at.checked_add(word(bytes, at + 4)?)?;
        let command = bytes.get(at..end)?;
        at = end;
        if kind != 2 {
            continue;
        }
        let entries = word(command, 8)?;
        let count = word(command, 12)?;
        let strings = word(command, 16)?;
        let names = bytes.get(strings..strings.checked_add(word(command, 20)?)?)?;
        let records = bytes.get(entries..entries.checked_add(count.checked_mul(16)?)?)?;
        let (records, _) = records.as_chunks::<16>();
        for (index, record) in records.iter().enumerate() {
            let flags = record[4];
            if flags & 0xe1 != 1 {
                continue;
            }
            let name = word(record, 0)?;
            let tail = names.get(name..)?;
            let name_end = memchr::memchr(0, tail)?;
            visit(Symbol {
                name: &tail[..name_end],
                name_offset: strings + name,
                flags,
                flag_offset: entries + index * 16 + 4,
                descriptor: u16::from_le_bytes([record[6], record[7]]),
                value: u64::from_le_bytes(record[8..].try_into().ok()?),
            })?;
        }
        return Some(());
    }
    None
}

struct Symbol<'a> {
    name: &'a [u8],
    name_offset: usize,
    flags: u8,
    flag_offset: usize,
    descriptor: u16,
    value: u64,
}

impl Symbol<'_> {
    fn defined(&self) -> bool {
        self.flags & 0x0e == 0x0e
    }

    fn undefined(&self) -> bool {
        self.flags & 0x0e == 0 && self.value == 0
    }
}

/// Moving a private definition into its own unit must not change what
/// the executable exports to native libraries.
pub(super) fn private_root(bytes: &[u8]) -> bool {
    symbols(bytes, object::macho::MH_OBJECT, |symbol| {
        (symbol.undefined()
            || (symbol.defined() && (symbol.flags & PRIVATE != 0 || symbol.name == ENTRY)))
            .then_some(())
    })
    .is_some()
}

pub(super) fn interface(bytes: &[u8], root_unit: bool) -> Option<Interface> {
    let limit = if root_unit { 256 * 1024 } else { 64 * 1024 };
    if bytes.len() > limit {
        return None;
    }
    use object::{Object, ObjectSection, ObjectSymbol, SectionFlags};
    let file = object::File::parse(bytes).ok()?;
    if root_unit
        && file.sections().any(|section| {
            matches!(section.flags(), SectionFlags::MachO { flags }
                if matches!(flags & 0xff, 0x09 | 0x0a | 0x15 | 0x16))
        })
    {
        return None;
    }
    let text: BTreeSet<_> = file
        .symbols()
        .filter(|symbol| symbol.kind() == object::SymbolKind::Text)
        .filter_map(|symbol| symbol.name().ok())
        .collect();
    let mut interface = Interface {
        bridge: None,
        exports: BTreeMap::new(),
        imports: BTreeMap::new(),
        dependency: None,
    };
    symbols(bytes, object::macho::MH_OBJECT, |symbol| {
        if symbol.name == ENTRY || symbol.name == SPLIT_ENTRY {
            return None;
        }
        let name = std::str::from_utf8(symbol.name).ok()?;
        if symbol.undefined() {
            interface
                .imports
                .entry(name.to_owned())
                .or_default()
                .insert(symbol.descriptor);
            return Some(());
        }
        if !symbol.defined()
            || symbol.flags & PRIVATE == 0
            || !name.starts_with("__ZN")
            || !text.contains(name)
            || (!root_unit
                && (symbol.descriptor & 0xc0 != 0
                    || !name.contains("__flux_definition_")
                    || !interface.exports.is_empty()))
        {
            return None;
        }
        if interface
            .exports
            .insert(name.to_owned(), (symbol.flags, symbol.descriptor))
            .is_some()
        {
            return None;
        }
        Some(())
    })?;
    (!interface.exports.is_empty()).then_some(interface)
}

impl Interface {
    /// Only the changed entry can import the changed dependency's definitions.
    /// Link them together, keeping those references private to the executable.
    pub(super) fn include_dependency(&mut self, index: usize, bytes: &[u8]) -> Option<()> {
        let other = interface(bytes, true)?;
        if !other
            .exports
            .keys()
            .any(|name| self.imports.contains_key(name))
            || other
                .exports
                .keys()
                .any(|name| self.exports.contains_key(name))
            || other
                .imports
                .keys()
                .any(|name| self.exports.contains_key(name))
        {
            return None;
        }
        for name in other.exports.keys() {
            self.imports.remove(name);
        }
        for (name, descriptors) in other.imports {
            self.imports.entry(name).or_default().extend(descriptors);
        }
        self.dependency = Some(Dependency {
            index,
            definitions: other.exports,
        });
        Some(())
    }

    pub(super) fn dependency_index(&self) -> Option<usize> {
        self.dependency.as_ref().map(|dep| dep.index)
    }

    pub(super) fn exports(&self) -> impl Iterator<Item = &String> {
        self.exports.keys()
    }
}

pub(super) fn expose(bytes: &[u8], names: &BTreeSet<String>) -> Option<Vec<u8>> {
    let mut output = bytes.to_vec();
    symbols(bytes, object::macho::MH_OBJECT, |symbol| {
        if symbol.defined() && names.contains(std::str::from_utf8(symbol.name).ok()?) {
            output[symbol.flag_offset] &= !PRIVATE;
        }
        Some(())
    })?;
    Some(output)
}

/// The library can ask the executable for only the surviving dynamic imports.
pub(super) fn bridge_symbols(
    bytes: &[u8],
    public_exports: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    use object::macho::{DYNAMIC_LOOKUP_ORDINAL, MH_DYLIB, MH_TWOLEVEL};
    let flags = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?);
    if flags & MH_TWOLEVEL == 0 {
        return None;
    }
    let mut imports = BTreeSet::new();
    let mut missing_exports = public_exports.clone();
    symbols(bytes, MH_DYLIB, |symbol| {
        if symbol.undefined() && (symbol.descriptor >> 8) as u8 == DYNAMIC_LOOKUP_ORDINAL {
            imports.insert(std::str::from_utf8(symbol.name).ok()?.to_owned());
        } else if symbol.defined() && symbol.flags & PRIVATE == 0 {
            missing_exports.remove(std::str::from_utf8(symbol.name).ok()?);
        }
        Some(())
    })?;
    missing_exports.is_empty().then_some(imports)
}

pub(super) fn executable_exports(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let mut exports = BTreeSet::new();
    symbols(bytes, object::macho::MH_EXECUTE, |symbol| {
        if symbol.defined()
            && symbol.flags & PRIVATE == 0
            && !matches!(symbol.name, ENTRY | b"__mh_execute_header")
        {
            exports.insert(std::str::from_utf8(symbol.name).ok()?.to_owned());
        }
        Some(())
    })?;
    Some(exports)
}

#[derive(Default)]
pub(super) struct Main {
    count: usize,
    pub(super) hot_exports: BTreeSet<String>,
    pub(super) library_exports: BTreeSet<String>,
}

impl Main {
    pub(super) fn one(&self) -> bool {
        self.count == 1
    }

    pub(super) fn stable<'a>(
        &mut self,
        bytes: &'a [u8],
        interface: &Interface,
    ) -> Option<std::borrow::Cow<'a, [u8]>> {
        use std::borrow::Cow;
        let mut entry = None;
        let mut flags = Vec::new();
        symbols(bytes, object::macho::MH_OBJECT, |symbol| {
            let name = std::str::from_utf8(symbol.name).ok()?;
            if interface
                .dependency
                .as_ref()
                .is_some_and(|dep| dep.definitions.contains_key(name))
            {
                // A stable caller could still be using the old signature.
                return None;
            }
            if symbol.name == ENTRY {
                if !symbol.defined() || entry.is_some() {
                    return None;
                }
                entry = Some(symbol.name_offset);
                flags.push(symbol.flag_offset);
                self.count += 1;
                self.library_exports.insert("_fent".to_owned());
            } else if symbol.name == SPLIT_ENTRY {
                return None;
            } else if interface.exports.contains_key(name) {
                if !symbol.undefined() {
                    // Never split competing external definitions across images.
                    return None;
                }
                self.hot_exports.insert(name.to_owned());
            } else if symbol.defined() && interface.imports.contains_key(name) {
                self.library_exports.insert(name.to_owned());
                if symbol.flags & PRIVATE != 0 {
                    flags.push(symbol.flag_offset);
                }
            }
            Some(())
        })?;
        if flags.is_empty() {
            return Some(Cow::Borrowed(bytes));
        }
        let mut bytes = bytes.to_vec();
        if let Some(at) = entry {
            bytes[at..at + ENTRY.len()].copy_from_slice(SPLIT_ENTRY);
        }
        for flag in flags {
            bytes[flag] &= !PRIVATE;
        }
        Some(Cow::Owned(bytes))
    }
}

/// Dead stripping can join code through unwind records. Check the signed
/// image too, before installing it. No data or additional dynamic bindings
/// may have followed a selected specialization into the executable.
pub(super) fn closed_image(bytes: &[u8], exports: &BTreeSet<String>) -> Option<()> {
    use object::{Object, ObjectSection};
    let file = object::File::parse(bytes).ok()?;
    for section in file.sections() {
        if !matches!(
            section.name().ok()?,
            "__text" | "__stubs" | "__unwind_info" | "__eh_frame" | "__got"
        ) {
            return None;
        }
    }
    symbols(bytes, object::macho::MH_EXECUTE, |symbol| {
        (!symbol.undefined() || symbol.name == SPLIT_ENTRY).then_some(())
    })?;
    (executable_exports(bytes)? == *exports).then_some(())
}

/// Only direct branches may pull a private specialization into both images.
/// Data, function addresses and lifecycle records need a single owner.
fn direct_calls(bytes: &[u8], name: Option<&str>) -> Option<BTreeSet<String>> {
    use object::macho::*;
    use object::read::macho::{MachHeader, MachOFile64};
    use object::{LittleEndian, Object, ObjectSection, ObjectSymbol, SymbolIndex};
    let file = MachOFile64::<LittleEndian>::parse(bytes).ok()?;
    let endian = file.endian();
    if file.macho_header().flags(endian) & MH_SUBSECTIONS_VIA_SYMBOLS == 0 {
        return None;
    }
    let text = file.section_by_name("__text")?;
    for section in file.sections() {
        let flags = section.macho_section().flags.get(endian);
        if flags & S_ATTR_NO_DEAD_STRIP != 0
            || !matches!(
                flags & SECTION_TYPE,
                S_REGULAR | S_CSTRING_LITERALS | S_COALESCED
            )
            || !matches!(
                section.name().ok()?,
                "__text" | "__const" | "__compact_unwind" | "__eh_frame" | "__cstring"
            )
            || (name.is_none()
                && section.index() != text.index()
                && section.name().ok()? != "__compact_unwind")
        {
            return None;
        }
    }
    let mut start = text.address();
    let mut end = start.checked_add(text.size())?;
    if let Some(name) = name {
        let symbol = file.symbol_by_name(name)?;
        if symbol.section_index() != Some(text.index()) || !symbol.is_weak() {
            return None;
        }
        start = symbol.address();
    }
    for other in file.symbols() {
        let desc = other.macho_symbol().n_desc.get(endian);
        if desc & N_NO_DEAD_STRIP != 0 {
            return None;
        }
        // Only ordinary symbols start a new dead-strip atom. Ignore
        // alternate entries and assembler-local labels inside this body.
        if name.is_some()
            && other.section_index() == Some(text.index())
            && other.address() > start
            && desc & N_ALT_ENTRY == 0
        {
            let label = other.name_bytes().ok()?;
            if !label.starts_with(b"L") && !label.starts_with(b"ltmp") {
                end = end.min(other.address());
            }
        }
    }
    let mut calls = BTreeSet::new();
    for reloc in text.macho_relocations().ok()? {
        if reloc.r_scattered(endian, CPU_TYPE_ARM64) {
            return None;
        }
        let info = reloc.info(endian);
        let at = u64::from(info.r_address);
        if !(start..end).contains(&text.address().checked_add(at)?) {
            continue;
        }
        if info.r_type != ARM64_RELOC_BRANCH26
            || !info.r_extern
            || !info.r_pcrel
            || info.r_length != 2
        {
            return None;
        }
        let insn = text.data_range(text.address() + at, 4).ok()??;
        // No in-place addend or branch into the middle of a definition.
        if !matches!(
            u32::from_le_bytes(insn.try_into().ok()?),
            0x14000000 | 0x94000000
        ) {
            return None;
        }
        let target = file
            .symbol_by_index(SymbolIndex(info.r_symbolnum as usize))
            .ok()?;
        if name.is_none() && target.section_index() == Some(text.index()) {
            continue;
        }
        let name = target.name().ok()?;
        if !name.starts_with("__ZN") {
            return None;
        }
        calls.insert(name.to_owned());
    }
    Some(calls)
}

impl Interface {
    pub(super) fn direct_imports(&self, bytes: &[u8]) -> bool {
        direct_calls(bytes, None).is_some_and(|calls| calls.iter().eq(self.imports.keys()))
    }

    /// Keep the same checked bridge. Extra definitions must be private to
    /// the current object. Resolve new branches only in the exact, verified
    /// specialization payload that produced the stable library.
    pub(super) fn providers(
        &self,
        prepared: &super::Prepared,
        inputs: &[super::ObjectInput<'_>],
        revisions: &[Option<super::ImageObjectRevision>],
    ) -> Option<Vec<usize>> {
        use object::macho::{MH_OBJECT, N_WEAK_DEF};
        let (bridge, _) = self.bridge.as_ref()?;
        if self.bridge != prepared.interface.bridge
            || self.dependency.is_some()
            || prepared.interface.dependency.is_some()
            || prepared.exports.len() != 1
            || !prepared.exports.contains(bridge)
            || self.exports.get(bridge)? != prepared.interface.exports.get(bridge)?
            || self
                .exports
                .iter()
                .any(|(name, (_, desc))| name != bridge && *desc != N_WEAK_DEF)
            || self
                .imports
                .values()
                .any(|flags| flags.iter().any(|&d| d != 0))
        {
            return None;
        }
        // Bound work before scanning large inputs for each new call layer.
        if self.exports.len() > 9 || self.imports.len() > 8 {
            return None;
        }
        let mut needed = self.imports.keys().cloned().collect::<BTreeSet<_>>();
        let mut included = BTreeSet::new();
        let mut resolved = BTreeSet::new();
        loop {
            if needed.len() + resolved.len() > 8 {
                return None;
            }
            let mut owners = BTreeMap::new();
            for (i, input) in inputs.iter().enumerate() {
                if i == prepared.hot {
                    continue;
                }
                symbols(input.bytes, MH_OBJECT, |sym| {
                    if !sym.name.starts_with(b"__ZN") {
                        return Some(());
                    }
                    if sym.name != bridge.as_bytes()
                        && self.exports.keys().any(|n| n.as_bytes() == sym.name)
                    {
                        // A stable caller or a competing definition.
                        return None;
                    }
                    if !sym.undefined()
                        && let Some(name) = needed.iter().find(|n| n.as_bytes() == sym.name)
                        && (!matches!(
                            revisions[i],
                            Some(super::ImageObjectRevision::Specializations(..))
                        ) || !sym.defined()
                            || sym.flags & PRIVATE == 0
                            || sym.descriptor != N_WEAK_DEF
                            || owners.insert(name.to_owned(), i).is_some())
                    {
                        return None;
                    }
                    Some(())
                })?;
            }
            if needed.len() != owners.len() {
                return None;
            }
            resolved.append(&mut needed);
            for (name, index) in owners {
                included.insert(index);
                let calls = direct_calls(inputs[index].bytes, Some(&name))?;
                needed.extend(calls.difference(&resolved).cloned());
            }
            if needed.is_empty() {
                break;
            }
        }
        Some(included.into_iter().collect())
    }
}
