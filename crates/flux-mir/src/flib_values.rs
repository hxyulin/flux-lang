//! Independently encoded data tables in package MIR.

use super::storage::{DeferredBytes, DeferredSpan};
use super::{DeferredFunctionSource, boundary, decode_map_key};
use crate::eval::{ConstValues, Value};
use flux_hir::flib::{AllocationBudget, Decode, Decoder, Encode, Encoder, Error, IdMap};
use flux_hir::{Const, ConstId, ItemTree};
use flux_ty::Signatures;
use rustc_hash::FxHashSet;
use std::sync::{Arc, OnceLock};

pub(super) const HEADER: u32 = u32::MAX;
const MIN_TABLES: usize = 128;
const MIN_PAYLOAD: usize = 64 * 1024;
const LARGE_TABLE_FIELDS: usize = 1024;

type ValueRow<'a> = (ConstId, &'a Value);

// These tables have no static, function or vtable references. Discovering
// codegen roots can therefore leave rolled-up data tables unread.
fn is_table(value: &Value, seen: &mut FxHashSet<(usize, bool)>, depth: u32) -> bool {
    if depth > 128 {
        return false;
    }
    match value {
        Value::Int { .. } | Value::Bool(_) | Value::Float { .. } => true,
        Value::Ref(value) => {
            let key = (Arc::as_ptr(value) as usize, false);
            seen.contains(&key) || is_table(value, seen, depth + 1) && seen.insert(key)
        }
        Value::Aggregate(values) => {
            let key = (values.as_ptr() as usize, true);
            seen.contains(&key)
                || values.iter().all(|value| is_table(value, seen, depth + 1)) && seen.insert(key)
        }
        _ => false,
    }
}

pub(super) fn defer_large_tables() -> bool {
    std::env::var_os("FLUX_EXPERIMENT_LAZY_DATA_VALUES").is_some()
}

fn has_large_allocation(value: &Value, seen: &mut FxHashSet<(usize, bool)>, depth: u32) -> bool {
    if depth > 128 {
        return false;
    }
    match value {
        Value::Ref(value) => {
            seen.insert((Arc::as_ptr(value) as usize, false))
                && has_large_allocation(value, seen, depth + 1)
        }
        Value::Aggregate(values) => {
            values.len() >= LARGE_TABLE_FIELDS
                || seen.insert((values.as_ptr() as usize, true))
                    && values
                        .iter()
                        .any(|value| has_large_allocation(value, seen, depth + 1))
        }
        _ => false,
    }
}

pub(super) fn partition<'a>(
    rows: &mut Vec<ValueRow<'a>>,
    items: &ItemTree,
    large_tables: bool,
) -> Vec<ValueRow<'a>> {
    let many = rows.len() >= MIN_TABLES;
    if !many && !large_tables {
        return Vec::new();
    }
    let mut seen = FxHashSet::default();
    let mut allocations = FxHashSet::default();
    let mut tables = Vec::new();
    rows.retain(|&(id, value)| {
        let item = &items.consts[id];
        let mut large = || {
            allocations.clear();
            has_large_allocation(value, &mut allocations, 0)
        };
        if (many && item.is_static.is_none() || large_tables && !item.is_static_mut() && large())
            && is_table(value, &mut seen, 0)
        {
            tables.push((id, value));
            false
        } else {
            true
        }
    });
    tables
}

/// An archive preserves sharing within each value group, but not across
/// groups or with earlier bodies. Use both possible table boundaries for
/// hashing, independent of whether this build defers large tables.
pub(super) fn encode_interface(
    mut rows: Vec<ValueRow<'_>>,
    library: Option<&ItemTree>,
    e: &mut Encoder,
) -> Result<(), Error> {
    if let Some(items) = library {
        let tables = partition(&mut rows, items, false);
        let large = partition(&mut rows, items, true);
        encode(&tables, e)?;
        encode(&large, e)?;
    }
    encode(&rows, e)
}

pub(super) fn encode(rows: &[ValueRow<'_>], e: &mut Encoder) -> Result<(), Error> {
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
pub(crate) struct DeferredValues(Vec<Arc<ValueGroup>>);

#[derive(Debug)]
struct ValueGroup {
    bytes: DeferredBytes,
    payload: DeferredSpan,
    keys: Vec<ConstId>,
    ids: IdMap,
    budget: AllocationBudget,
    validation: OnceLock<Arc<crate::imported::ValidationContext>>,
    values: OnceLock<Result<Vec<Value>, Error>>,
}

impl DeferredValues {
    pub(crate) fn fork_imports(
        &self,
        budget: &mut impl FnMut(&AllocationBudget) -> AllocationBudget,
    ) -> Self {
        Self(
            self.0
                .iter()
                .map(|group| {
                    Arc::new(ValueGroup {
                        bytes: group.bytes.clone(),
                        payload: group.payload.clone(),
                        keys: group.keys.clone(),
                        ids: group.ids.clone(),
                        budget: budget(&group.budget),
                        validation: OnceLock::new(),
                        values: group.values.clone(),
                    })
                })
                .collect(),
        )
    }

    pub(crate) fn pin_validation(&mut self, context: &Arc<crate::imported::ValidationContext>) {
        for group in &self.0 {
            group.validation.get_or_init(|| context.clone());
        }
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = ConstId> + '_ {
        self.0.iter().flat_map(|group| group.keys.iter().copied())
    }

    pub(crate) fn contains(&self, id: ConstId) -> bool {
        self.0
            .iter()
            .any(|group| group.keys.binary_search(&id).is_ok())
    }

    pub(crate) fn get(
        &self,
        id: ConstId,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> Result<Option<&Value>, Error> {
        for group in &self.0 {
            if let Ok(index) = group.keys.binary_search(&id) {
                let values = group.values.get_or_init(|| {
                    let (items, sigs) = group
                        .validation
                        .get()
                        .map_or((items, sigs), |context| (&*context.items, &*context.sigs));
                    let bytes = group.bytes.read(&group.payload)?;
                    let mut d = Decoder::with_ids(&bytes, group.ids.clone())
                        .with_allocation_budget(group.budget.clone());
                    read_values(&group.keys, &mut d, items, sigs)
                });
                return values
                    .as_ref()
                    .map(|values| Some(&values[index]))
                    .map_err(Clone::clone);
            }
        }
        Ok(None)
    }

    pub(crate) fn error(&self) -> Option<&Error> {
        self.0
            .iter()
            .find_map(|group| group.values.get()?.as_ref().err())
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        self.0.extend(other.0.iter().cloned());
    }
}

pub(super) fn decode(
    values: &mut ConstValues,
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
    source: Option<DeferredFunctionSource<'_>>,
) -> Result<(), Error> {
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
    let length = u32::decode(d)? as usize;
    let remaining = d.remaining();
    let records = d.read(length)?;
    let budget = d.share_allocation_budget();
    if let Some(source) = source.filter(|_| length >= MIN_PAYLOAD || defer_large_tables()) {
        let start = source
            .section_end
            .checked_sub(remaining)
            .ok_or(Error::new("invalid constant value section bounds"))?;
        let end = start
            .checked_add(length)
            .filter(|&end| end <= source.bytes.len())
            .ok_or(Error::new("invalid constant value group bounds"))?;
        values.deferred.0.push(Arc::new(ValueGroup {
            payload: source.bytes.span(start..end, records),
            bytes: source.bytes,
            keys,
            ids: d.ids.clone(),
            budget,
            validation: OnceLock::new(),
            values: OnceLock::new(),
        }));
    } else {
        let mut group = Decoder::with_ids(records, d.ids.clone()).with_allocation_budget(budget);
        let decoded = read_values(&keys, &mut group, items, sigs)?;
        for (id, value) in keys.into_iter().zip(decoded) {
            values.items.insert(id, value);
        }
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
        if !is_table(&value, &mut seen, 0) {
            return Err(Error::new("invalid indexed data table"));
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
            encode(&[(id, value)], &mut e).unwrap();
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
            assert!(data.deferred.0[0].values.get().is_none());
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
        assert!(partition(&mut rows, &hir.items, false).is_empty());
        let deferred = partition(&mut rows, &hir.items, true);
        assert_eq!(deferred.len(), 1);
        assert!(hir.items.consts[rows[0].0].is_static_mut());
        let id = deferred[0].0;
        let mut e = Encoder::new();
        encode(&deferred, &mut e).unwrap();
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
}
