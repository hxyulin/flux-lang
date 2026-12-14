//! Independently encoded data values in package MIR.

use super::storage::{DeferredBytes, DeferredSpan};
use super::{DeferredFunctionSource, boundary, decode_map_key};
use crate::eval::{ConstValues, Value};
use flux_hir::flib::{AllocationBudget, Decode, Decoder, Encode, Encoder, Error, IdMap};
use flux_hir::{Const, ConstId, ItemTree};
use flux_ty::Signatures;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, OnceLock};

pub(super) const HEADER: u32 = u32::MAX;
const MIN_TABLES: usize = 128;
/// A group with a smaller payload is decoded with the rest of the section.
const MIN_PAYLOAD: usize = 16 * 1024;
/// A value with this many scalars, references and aggregates is read on its own.
const LARGE_VALUE_NODES: usize = 1024;

type ValueRow<'a> = (ConstId, &'a Value);

// Plain data has no static, function or vtable references. Discovering
// codegen roots can therefore leave it unread.
fn is_plain(value: &Value, seen: &mut FxHashSet<(usize, bool)>, depth: u32) -> bool {
    if depth > 128 {
        return false;
    }
    match value {
        Value::Int { .. } | Value::Bool(_) | Value::Float { .. } => true,
        Value::Ref(value) => {
            let key = (Arc::as_ptr(value) as usize, false);
            seen.contains(&key) || is_plain(value, seen, depth + 1) && seen.insert(key)
        }
        Value::Aggregate(values) | Value::Variant { fields: values, .. } => {
            let key = (values.as_ptr() as usize, true);
            seen.contains(&key)
                || values.iter().all(|value| is_plain(value, seen, depth + 1)) && seen.insert(key)
        }
        _ => false,
    }
}

/// Counts the nodes of plain data up to `limit`, each shared allocation once.
/// The count of one value does not depend on what it shares with others,
/// which an archive does not preserve.
fn count_nodes(
    value: &Value,
    seen: &mut FxHashSet<(usize, bool)>,
    count: &mut usize,
    limit: usize,
) {
    *count += 1;
    if *count >= limit {
        return;
    }
    match value {
        Value::Ref(value) => {
            if seen.insert((Arc::as_ptr(value) as usize, false)) {
                count_nodes(value, seen, count, limit);
            }
        }
        Value::Aggregate(values) | Value::Variant { fields: values, .. } => {
            if seen.insert((values.as_ptr() as usize, true)) {
                for value in values.iter() {
                    count_nodes(value, seen, count, limit);
                    if *count >= limit {
                        return;
                    }
                }
            }
        }
        _ => {}
    }
}

/// The plain data of a crate that its archive stores apart from other values.
#[derive(Default)]
pub(super) struct Tables<'a> {
    /// The small constants of a crate with many values, read together.
    small: Vec<ValueRow<'a>>,
    /// Large constants and immutable statics, each read on its own.
    large: Vec<ValueRow<'a>>,
}

impl Tables<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.small.is_empty() && self.large.is_empty()
    }

    fn groups(&self) -> impl Iterator<Item = &[ValueRow<'_>]> {
        (!self.small.is_empty())
            .then_some(self.small.as_slice())
            .into_iter()
            .chain(self.large.chunks(1))
    }
}

/// Moves the plain data that an archive stores in groups out of `rows`.
/// The choice reads only each value and its item, so a crate's values
/// partition the same way before and after an archive round trip.
pub(super) fn partition<'a>(rows: &mut Vec<ValueRow<'a>>, items: &ItemTree) -> Tables<'a> {
    let many = rows.len() >= MIN_TABLES;
    let mut plain = FxHashSet::default();
    let mut allocations = FxHashSet::default();
    let mut tables = Tables::default();
    rows.retain(|&(id, value)| {
        let item = &items.consts[id];
        if item.is_static_mut() || item.extern_symbol.is_some() || !is_plain(value, &mut plain, 0) {
            return true;
        }
        allocations.clear();
        let mut nodes = 0;
        count_nodes(value, &mut allocations, &mut nodes, LARGE_VALUE_NODES);
        if nodes >= LARGE_VALUE_NODES {
            tables.large.push((id, value));
            false
        } else if many && item.is_static.is_none() {
            tables.small.push((id, value));
            false
        } else {
            true
        }
    });
    tables
}

/// An archive preserves sharing within each value group, but not across
/// groups or with earlier bodies. Hash the groups an archive would store.
pub(super) fn encode_interface(
    mut rows: Vec<ValueRow<'_>>,
    library: Option<&ItemTree>,
    e: &mut Encoder,
) -> Result<(), Error> {
    if let Some(items) = library {
        encode_groups(&partition(&mut rows, items), e)?;
    }
    encode(&rows, e)
}

pub(super) fn encode_groups(tables: &Tables<'_>, e: &mut Encoder) -> Result<(), Error> {
    tables.groups().count().encode(e)?;
    for group in tables.groups() {
        encode(group, e)?;
    }
    Ok(())
}

fn encode(rows: &[ValueRow<'_>], e: &mut Encoder) -> Result<(), Error> {
    rows.len().encode(e)?;
    for (id, _) in rows {
        id.encode(e)?;
    }
    e.independent_records(|records| {
        for (_, value) in rows {
            value.encode(records)?;
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DeferredValues {
    archives: Vec<Arc<Archive>>,
    /// The archive, group and row of each value.
    locations: FxHashMap<ConstId, (u32, u32, u32)>,
}

#[derive(Debug)]
struct Archive {
    bytes: DeferredBytes,
    ids: IdMap,
    budget: AllocationBudget,
    validation: OnceLock<Arc<crate::imported::ValidationContext>>,
    groups: Vec<Group>,
}

#[derive(Debug, Clone)]
struct Group {
    payload: DeferredSpan,
    keys: Vec<ConstId>,
    values: OnceLock<Result<Vec<Value>, Error>>,
}

impl Archive {
    /// The checked values of `group`, read on the first call.
    fn values<'a>(
        &self,
        group: &'a Group,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> &'a Result<Vec<Value>, Error> {
        group.values.get_or_init(|| {
            let (items, sigs) = self
                .validation
                .get()
                .map_or((items, sigs), |context| (&*context.items, &*context.sigs));
            let bytes = self.bytes.read(&group.payload)?;
            let mut d = Decoder::with_ids(&bytes, self.ids.clone())
                .with_allocation_budget(self.budget.clone());
            read_values(&group.keys, &mut d, items, sigs)
        })
    }
}

impl DeferredValues {
    pub(crate) fn fork_imports(
        &self,
        budget: &mut impl FnMut(&AllocationBudget) -> AllocationBudget,
    ) -> Self {
        Self {
            archives: self
                .archives
                .iter()
                .map(|archive| {
                    Arc::new(Archive {
                        bytes: archive.bytes.clone(),
                        ids: archive.ids.clone(),
                        budget: budget(&archive.budget),
                        validation: OnceLock::new(),
                        groups: archive.groups.clone(),
                    })
                })
                .collect(),
            locations: self.locations.clone(),
        }
    }

    pub(crate) fn pin_validation(&mut self, context: &Arc<crate::imported::ValidationContext>) {
        for archive in &self.archives {
            archive.validation.get_or_init(|| context.clone());
        }
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = ConstId> + '_ {
        self.locations.keys().copied()
    }

    pub(crate) fn contains(&self, id: ConstId) -> bool {
        self.locations.contains_key(&id)
    }

    /// The number of decoded and stored groups.
    pub(crate) fn counts(&self) -> (usize, usize) {
        let groups = self.archives.iter().flat_map(|archive| &archive.groups);
        groups.fold((0, 0), |(read, count), group| {
            (read + usize::from(group.values.get().is_some()), count + 1)
        })
    }

    /// A task that reads the unread groups that hold a static, for a program
    /// that emits every static. It reads with the pinned tables, and an error
    /// stays with its group for the first reader.
    pub(crate) fn static_reader(&self) -> Option<impl FnOnce() + Send + 'static> {
        let pinned = |archive: &&Arc<Archive>| archive.validation.get().is_some();
        let archives: Vec<_> = self.archives.iter().filter(pinned).cloned().collect();
        (!archives.is_empty()).then(|| {
            move || {
                for archive in &archives {
                    let Some(context) = archive.validation.get() else {
                        continue;
                    };
                    let is_static = |id: &ConstId| context.items.consts[*id].is_static.is_some();
                    for group in &archive.groups {
                        if group.values.get().is_none() && group.keys.iter().any(is_static) {
                            archive.values(group, &context.items, &context.sigs);
                        }
                    }
                }
            }
        })
    }

    pub(crate) fn get(
        &self,
        id: ConstId,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> Result<Option<&Value>, Error> {
        let Some(&(archive, group, index)) = self.locations.get(&id) else {
            return Ok(None);
        };
        let archive = &self.archives[archive as usize];
        let values = archive.values(&archive.groups[group as usize], items, sigs);
        values
            .as_ref()
            .map(|values| Some(&values[index as usize]))
            .map_err(Clone::clone)
    }

    pub(crate) fn error(&self) -> Option<&Error> {
        self.archives
            .iter()
            .flat_map(|archive| &archive.groups)
            .find_map(|group| group.values.get()?.as_ref().err())
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        let offset = self.archives.len() as u32;
        self.archives.extend(other.archives.iter().cloned());
        self.locations.extend(
            other
                .locations
                .iter()
                .map(|(&id, &(archive, group, index))| (id, (archive + offset, group, index))),
        );
    }
}

/// Reads what [`encode_groups`] stored. A group with a large payload stays
/// unread until something names one of its values.
pub(super) fn decode(
    values: &mut ConstValues,
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
    source: Option<DeferredFunctionSource<'_>>,
) -> Result<(), Error> {
    let count = d.length()?;
    let budget = d.share_allocation_budget();
    let mut deferred = Vec::new();
    let mut rows = Vec::new();
    for _ in 0..count {
        let n = d.length()?;
        let mut keys = Vec::with_capacity(n);
        for _ in 0..n {
            let id = decode_map_key::<Const>(d)?;
            if keys.last().is_some_and(|&last| last >= id)
                || values.contains_item(id)
                || items
                    .consts
                    .get(id)
                    .is_none_or(|def| def.is_static_mut() || def.extern_symbol.is_some())
                || sigs.consts.get(id).is_none()
            {
                return Err(Error::new("invalid indexed constant value"));
            }
            keys.push(id);
        }
        if keys.is_empty() {
            return Err(Error::new("empty indexed constant value group"));
        }
        let length = u32::decode(d)? as usize;
        let remaining = d.remaining();
        let records = d.read(length)?;
        if let Some(source) = source.as_ref().filter(|_| length >= MIN_PAYLOAD) {
            let start = source
                .section_end
                .checked_sub(remaining)
                .ok_or(Error::new("invalid constant value section bounds"))?;
            let end = start
                .checked_add(length)
                .filter(|&end| end <= source.bytes.len())
                .ok_or(Error::new("invalid constant value group bounds"))?;
            let archive = values.deferred.archives.len() as u32;
            for (index, &id) in keys.iter().enumerate() {
                let location = (archive, deferred.len() as u32, index as u32);
                if values.deferred.locations.insert(id, location).is_some() {
                    return Err(Error::new("duplicate indexed constant value"));
                }
            }
            deferred.push(Group {
                payload: source.bytes.span(start..end, records),
                keys,
                values: OnceLock::new(),
            });
        } else {
            let mut group =
                Decoder::with_ids(records, d.ids.clone()).with_allocation_budget(budget.clone());
            let decoded = read_values(&keys, &mut group, items, sigs)?;
            rows.extend(keys.into_iter().zip(decoded));
        }
    }
    for (id, value) in rows {
        if values.contains_item(id) {
            return Err(Error::new("duplicate indexed constant value"));
        }
        values.items.insert(id, value);
    }
    if let Some(source) = source.filter(|_| !deferred.is_empty()) {
        values.deferred.archives.push(Arc::new(Archive {
            bytes: source.bytes,
            ids: d.ids.clone(),
            budget,
            validation: OnceLock::new(),
            groups: deferred,
        }));
    }
    Ok(())
}

fn read_values(
    keys: &[ConstId],
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
) -> Result<Vec<Value>, Error> {
    let mut seen = FxHashSet::default();
    let mut values = Vec::with_capacity(keys.len());
    for &id in keys {
        let value = Value::decode(d)?;
        if !is_plain(&value, &mut seen, 0) {
            return Err(Error::new("invalid indexed data value"));
        }
        let ty = *sigs
            .consts
            .get(id)
            .ok_or(Error::new("missing constant signature"))?;
        boundary::value_for(&value, ty, items, sigs, 0)?;
        values.push(value);
    }
    d.finish()?;
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flux_ty::IntTy;

    #[test]
    fn interface_values_do_not_depend_on_sharing_with_earlier_bodies() {
        use flux_hir::flib::{IdKind, Positions};

        let encode = |shared: bool, value: bool| {
            let mut e = Encoder::new();
            e.ids.mark_owned(IdKind::Const, 0);
            let earlier = Value::Ref(Arc::new(Value::Bool(true)));
            earlier.encode(&mut e).unwrap();
            let mut mir = crate::FileMir::default();
            mir.const_values.items.insert(
                ConstId::from_raw(0),
                if shared {
                    earlier
                } else {
                    Value::Ref(Arc::new(Value::Bool(value)))
                },
            );
            mir.encode_interface(&mut e, |_| true, |_| true, None, |_, _| Positions::Omitted)
                .unwrap();
            e.into_bytes()
        };
        assert_eq!(encode(true, true), encode(false, true));
        assert_ne!(encode(true, true), encode(false, false));
    }

    #[test]
    fn interface_values_do_not_depend_on_sharing_across_table_groups() {
        let source: String = (0..MIN_TABLES)
            .map(|i| format!("const C{i}: () = ();\n"))
            .collect();
        let (_, _, hir) = flux_hir::lower_text("constants.rs", &source);
        let items = &hir.items;
        let ids: Vec<_> = items
            .consts
            .iter()
            .filter(|(_, def)| items.modules[def.loc.module].krate == items.main_crate())
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids.len(), MIN_TABLES);
        let payload = |shared| {
            let fields: Arc<[Value]> = Arc::new([]);
            let table = Value::Aggregate(fields.clone());
            let other = Value::InteriorRef(Arc::new(Value::Aggregate(if shared {
                fields
            } else {
                Arc::new([])
            })));
            let mut rows: Vec<_> = ids.iter().map(|&id| (id, &table)).collect();
            rows[0].1 = &other;
            let mut e = Encoder::new();
            encode_interface(rows, Some(items), &mut e).unwrap();
            e.into_bytes()
        };
        assert_eq!(payload(true), payload(false));
    }

    #[test]
    fn package_tables_validate_on_first_read() {
        let (_, _, hir) =
            flux_hir::lower_text("tables.rs", "pub const TABLE: &[u16] = &[7; 40000];");
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let id = hir
            .items
            .consts
            .iter()
            .find(|(_, def)| {
                hir.items.modules[def.loc.module].krate == hir.items.main_crate()
                    && def.name.is_some_and(|name| name.as_str() == "TABLE")
            })
            .unwrap()
            .0;
        let table = |ty| {
            Value::Ref(Arc::new(Value::Aggregate(
                vec![Value::Int { bits: 7, ty }; 40_000].into(),
            )))
        };
        let import = |value: &Value, sigs: &Signatures| {
            let mut e = Encoder::new();
            let tables = Tables {
                small: Vec::new(),
                large: vec![(id, value)],
            };
            encode_groups(&tables, &mut e).unwrap();
            let bytes = Arc::new(e.into_bytes());
            let mut d = Decoder::new(&bytes);
            let mut data = ConstValues::default();
            decode(
                &mut data,
                &mut d,
                &hir.items,
                sigs,
                Some(DeferredFunctionSource {
                    bytes: bytes.clone().into(),
                    section_end: bytes.len(),
                    defer_closures: false,
                    functions: &[],
                }),
            )
            .unwrap();
            d.finish().unwrap();
            assert!(data.contains_item(id));
            assert!(data.items.get(id).is_none());
            assert_eq!(data.deferred.counts(), (0, 1));
            data
        };
        let valid = table(IntTy::U16);
        let data = import(&valid, &typed.sigs);
        let copied = data.clone();
        let loaded = data.get_checked(id, &[], &hir.items, &typed.sigs).unwrap();
        assert_eq!(loaded, Some(&valid));
        let shared = copied
            .get_checked(id, &[], &hir.items, &typed.sigs)
            .unwrap();
        assert!(std::ptr::eq(loaded.unwrap(), shared.unwrap()));

        let mut data = import(&valid, &typed.sigs);
        data.deferred
            .pin_validation(&Arc::new(crate::imported::ValidationContext {
                items: Arc::new(hir.items.clone()),
                sigs: Arc::new(typed.sigs.clone()),
            }));
        assert_eq!(
            data.get_checked(id, &[], &ItemTree::default(), &Signatures::default()),
            Ok(Some(&valid)),
        );

        let invalid = table(IntTy::I16);
        let data = import(&invalid, &typed.sigs);
        let error = data
            .get_checked(id, &[], &hir.items, &typed.sigs)
            .unwrap_err();
        assert_eq!(data.deferred.error(), Some(&error));
    }

    #[test]
    fn a_large_immutable_static_can_be_the_only_deferred_value() {
        let (_, _, hir) = flux_hir::lower_text(
            "tables.rs",
            "pub static TABLE: [u16; 40000] = [7; 40000];\n\
             pub static mut MUTABLE: [u16; 40000] = [7; 40000];",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let fields = Value::Aggregate(
            vec![
                Value::Int {
                    bits: 7,
                    ty: IntTy::U16
                };
                40_000
            ]
            .into(),
        );
        let mut rows: Vec<_> = hir
            .items
            .consts
            .iter()
            .filter(|(_, item)| {
                hir.items.modules[item.loc.module].krate == hir.items.main_crate()
                    && item.is_static.is_some()
            })
            .map(|(id, _)| (id, &fields))
            .collect();
        assert_eq!(rows.len(), 2);
        let deferred = partition(&mut rows, &hir.items);
        assert!(deferred.small.is_empty());
        assert_eq!(deferred.large.len(), 1);
        assert_eq!(rows.len(), 1);
        assert!(hir.items.consts[rows[0].0].is_static_mut());
        let id = deferred.large[0].0;
        let mut e = Encoder::new();
        encode_groups(&deferred, &mut e).unwrap();
        let bytes = Arc::new(e.into_bytes());
        let mut d = Decoder::new(&bytes);
        let mut data = ConstValues::default();
        decode(
            &mut data,
            &mut d,
            &hir.items,
            &typed.sigs,
            Some(DeferredFunctionSource {
                bytes: bytes.clone().into(),
                section_end: bytes.len(),
                defer_closures: false,
                functions: &[],
            }),
        )
        .unwrap();
        d.finish().unwrap();
        assert!(data.contains_item(id));
        assert!(data.items.get(id).is_none());
        assert_eq!(
            data.get_checked(id, &[], &hir.items, &typed.sigs).unwrap(),
            Some(&fields),
        );
    }

    /// Lowers `source` and returns its own constants and statics by name.
    fn data_fixture(
        source: &str,
    ) -> (
        flux_hir::Hir,
        Signatures,
        impl Fn(&flux_hir::Hir, &str) -> ConstId,
    ) {
        let (_, _, hir) = flux_hir::lower_text("data.rs", source);
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let named = |hir: &flux_hir::Hir, name: &str| {
            hir.items
                .consts
                .iter()
                .find(|(_, def)| {
                    hir.items.modules[def.loc.module].krate == hir.items.main_crate()
                        && def.name.is_some_and(|found| found.as_str() == name)
                })
                .unwrap()
                .0
        };
        (hir, typed.sigs, named)
    }

    fn import(
        tables: &Tables<'_>,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> Result<ConstValues, Error> {
        let mut e = Encoder::new();
        encode_groups(tables, &mut e).unwrap();
        let bytes = Arc::new(e.into_bytes());
        let mut d = Decoder::new(&bytes);
        let mut data = ConstValues::default();
        decode(
            &mut data,
            &mut d,
            items,
            sigs,
            Some(DeferredFunctionSource {
                bytes: bytes.clone().into(),
                section_end: bytes.len(),
                defer_closures: false,
                functions: &[],
            }),
        )?;
        d.finish()?;
        Ok(data)
    }

    const ENUM_TABLES: &str = "#[derive(Clone, Copy)] pub enum Kind { Reg(u8), Imm }\n\
         pub static FORMS: [Kind; 20000] = [Kind::Reg(7); 20000];\n\
         pub const SAME: [Kind; 20000] = [Kind::Reg(7); 20000];\n\
         pub static SHORT: [Kind; 4] = [Kind::Imm; 4];\n\
         fn target() {}\n\
         pub static CALLS: [fn(); 20000] = [target as fn(); 20000];";

    fn kinds(hir: &flux_hir::Hir, payload: Value, len: usize) -> Value {
        let strukt = hir
            .items
            .structs
            .iter()
            .find(|(_, def)| {
                hir.items.modules[def.loc.module].krate == hir.items.main_crate()
                    && def.name.as_str() == "Kind"
            })
            .unwrap()
            .0;
        let row = Value::Variant {
            strukt,
            index: 0,
            fields: Arc::new([payload]),
        };
        Value::Aggregate(vec![row; len].into())
    }

    #[test]
    fn large_enum_data_gets_a_group_of_its_own_and_references_stay_eager() {
        let (hir, _, named) = data_fixture(ENUM_TABLES);
        let byte = Value::Int {
            bits: 7,
            ty: IntTy::U8,
        };
        let forms = kinds(&hir, byte.clone(), 20_000);
        let short = kinds(&hir, byte, 4);
        let target = hir
            .items
            .functions
            .iter()
            .find(|(_, def)| def.name.as_str() == "target")
            .unwrap()
            .0;
        let calls = Value::Aggregate(
            vec![
                Value::Function(flux_ty::Instance {
                    function: target,
                    args: &[],
                });
                20_000
            ]
            .into(),
        );
        // A value's group does not depend on what it shares with another.
        for shared in [true, false] {
            let same = if shared {
                forms.clone()
            } else {
                kinds(
                    &hir,
                    Value::Int {
                        bits: 7,
                        ty: IntTy::U8,
                    },
                    20_000,
                )
            };
            let mut rows = vec![
                (named(&hir, "FORMS"), &forms),
                (named(&hir, "SAME"), &same),
                (named(&hir, "SHORT"), &short),
                (named(&hir, "CALLS"), &calls),
            ];
            rows.sort_by_key(|row| row.0);
            let tables = partition(&mut rows, &hir.items);
            assert!(tables.small.is_empty());
            let mut large: Vec<_> = tables.large.iter().map(|row| row.0).collect();
            large.sort();
            let mut expected = vec![named(&hir, "FORMS"), named(&hir, "SAME")];
            expected.sort();
            assert_eq!(large, expected);
            assert_eq!(tables.groups().count(), 2);
            let mut eager: Vec<_> = rows.iter().map(|row| row.0).collect();
            eager.sort();
            let mut expected = vec![named(&hir, "SHORT"), named(&hir, "CALLS")];
            expected.sort();
            assert_eq!(eager, expected);
        }
    }

    #[test]
    fn the_static_reader_reads_the_groups_of_statics_with_pinned_tables() {
        let (hir, sigs, named) = data_fixture(ENUM_TABLES);
        let byte = |ty| Value::Int { bits: 7, ty };
        let forms = kinds(&hir, byte(IntTy::U8), 20_000);
        let (first, second) = (named(&hir, "FORMS"), named(&hir, "SAME"));
        let context = Arc::new(crate::imported::ValidationContext {
            items: Arc::new(hir.items.clone()),
            sigs: Arc::new(sigs.clone()),
        });
        let tables = Tables {
            small: Vec::new(),
            large: vec![(first, &forms), (second, &forms)],
        };
        let mut data = import(&tables, &hir.items, &sigs).unwrap();
        assert!(data.deferred.static_reader().is_none());
        data.deferred.pin_validation(&context);
        let reader = data.deferred.static_reader().unwrap();
        std::thread::spawn(reader).join().unwrap();
        // The constant's group stays unread.
        assert_eq!(data.deferred.counts(), (1, 2));
        assert_eq!(
            data.get_checked(first, &[], &hir.items, &sigs).unwrap(),
            Some(&forms)
        );
        assert_eq!(data.deferred.counts(), (1, 2));

        // What the reader rejects, the first use reports.
        let wrong = kinds(&hir, byte(IntTy::I16), 20_000);
        let tables = Tables {
            small: Vec::new(),
            large: vec![(first, &wrong)],
        };
        let mut data = import(&tables, &hir.items, &sigs).unwrap();
        data.deferred.pin_validation(&context);
        (data.deferred.static_reader().unwrap())();
        let error = data.deferred.error().cloned().unwrap();
        assert_eq!(
            data.get_checked(first, &[], &hir.items, &sigs).unwrap_err(),
            error
        );
    }

    #[test]
    fn enum_data_is_read_and_validated_one_group_at_a_time() {
        let (hir, sigs, named) = data_fixture(ENUM_TABLES);
        let byte = |ty| Value::Int { bits: 7, ty };
        let forms = kinds(&hir, byte(IntTy::U8), 20_000);
        let same = kinds(&hir, byte(IntTy::U8), 20_000);
        let (first, second) = (named(&hir, "FORMS"), named(&hir, "SAME"));
        let tables = Tables {
            small: Vec::new(),
            large: vec![(first, &forms), (second, &same)],
        };
        let data = import(&tables, &hir.items, &sigs).unwrap();
        assert_eq!(data.deferred.counts(), (0, 2));
        assert!(data.contains_item(first) && data.items.get(first).is_none());
        assert_eq!(
            data.get_checked(first, &[], &hir.items, &sigs).unwrap(),
            Some(&forms)
        );
        assert_eq!(data.deferred.counts(), (1, 2));
        // A fork reads its own copy of an unread group and keeps a read one.
        let fork = data
            .deferred
            .fork_imports(&mut AllocationBudget::forked_copies());
        assert_eq!(fork.counts(), (1, 2));
        assert_eq!(fork.get(second, &hir.items, &sigs).unwrap(), Some(&same));
        assert_eq!(data.deferred.counts(), (1, 2));
        let mut joined = DeferredValues::default();
        joined.extend(&fork);
        joined.extend(&DeferredValues::default());
        assert_eq!(joined.get(first, &hir.items, &sigs).unwrap(), Some(&forms));
        assert_eq!(joined.keys().count(), 2);

        // The first read rejects a payload of the wrong type, and a group
        // that holds anything but plain data.
        let wrong = kinds(&hir, byte(IntTy::I16), 20_000);
        let tables = Tables {
            small: Vec::new(),
            large: vec![(first, &wrong)],
        };
        let data = import(&tables, &hir.items, &sigs).unwrap();
        let error = data.get_checked(first, &[], &hir.items, &sigs).unwrap_err();
        assert_eq!(data.deferred.error(), Some(&error));
        let target = hir
            .items
            .functions
            .iter()
            .find(|(_, def)| def.name.as_str() == "target")
            .unwrap()
            .0;
        let calls = Value::Aggregate(
            vec![
                Value::Function(flux_ty::Instance {
                    function: target,
                    args: &[],
                });
                20_000
            ]
            .into(),
        );
        let tables = Tables {
            small: Vec::new(),
            large: vec![(named(&hir, "CALLS"), &calls)],
        };
        let data = import(&tables, &hir.items, &sigs).unwrap();
        assert_eq!(
            data.get_checked(named(&hir, "CALLS"), &[], &hir.items, &sigs),
            Err(Error::new("invalid indexed data value"))
        );

        // A small group is decoded and validated with the section.
        let short = kinds(&hir, byte(IntTy::U8), 4);
        let id = named(&hir, "SHORT");
        let tables = Tables {
            small: Vec::new(),
            large: vec![(id, &short)],
        };
        let data = import(&tables, &hir.items, &sigs).unwrap();
        assert_eq!(data.deferred.counts(), (0, 0));
        assert_eq!(data.items.get(id), Some(&short));
        let wrong = kinds(&hir, byte(IntTy::I16), 4);
        let tables = Tables {
            small: Vec::new(),
            large: vec![(id, &wrong)],
        };
        assert!(import(&tables, &hir.items, &sigs).is_err());
    }
}
