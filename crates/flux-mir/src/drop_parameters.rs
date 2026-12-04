//! Which type parameters each function can drop, directly or through a call.

use flux_hir::flib::{Decode, Decoder, Encode, Encoder, Error};
use flux_hir::{FunctionId, ItemTree, Owner};
use flux_ty::{ClosureOwner, Signatures, Ty, TyKind};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{FileMir, TerminatorKind};

/// The parameters one function can drop, by index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DropParameters {
    pub owned: FxHashSet<u32>,
    // A projection may return an owned value of a nested argument even when
    // the receiver itself is a reference or a non-owning wrapper.
    pub projected: FxHashSet<u32>,
}

impl DropParameters {
    fn extend(&mut self, other: Self) -> bool {
        let mut changed = false;
        for index in other.owned {
            changed |= self.owned.insert(index);
        }
        for index in other.projected {
            changed |= self.projected.insert(index);
        }
        changed
    }
}

pub(crate) type DropTable = FxHashMap<FunctionId, DropParameters>;

/// The drop parameters of a compilation's functions.
pub struct FileDropParameters<'a> {
    /// A staged suite's own functions. Their callees are in the suite too.
    staged: Option<&'a DropTable>,
    own: DropTable,
}

impl FileDropParameters<'_> {
    pub fn get(&self, id: FunctionId) -> Option<&DropParameters> {
        self.own
            .get(&id)
            .or_else(|| self.staged.and_then(|table| table.get(&id)))
    }

    /// Native drop glue follows ownership effects, not every type mentioned by a
    /// generic call. The finite parameter sets propagate through call edges without
    /// constructing the corresponding nested adapter types.
    pub fn collect<'a>(
        items: &ItemTree,
        sigs: &Signatures,
        mir: &'a FileMir,
    ) -> FileDropParameters<'a> {
        let functions = mir.shared_staged_functions();
        let staged = functions.and_then(|functions| functions.drop_parameters());
        let mut drops = FileDropParameters {
            staged,
            own: FxHashMap::default(),
        };
        let mut edges = Vec::new();
        let first = staged.map_or(0, |_| items.core.functions as usize);
        for (f, function) in items.functions.iter().skip(first) {
            if matches!(function.owner, Some(Owner::Trait(_))) && !mir.has_function_body(f) {
                let count = flux_ty::generic_names(items, function.owner, &function.generics).len();
                drops
                    .own
                    .entry(f)
                    .or_default()
                    .projected
                    .extend((0..count).map(|i| i as u32));
            }
        }
        let suite = mir.shared_builtin_mir().filter(|_| staged.is_none());
        let bodies =
            std::iter::once(mir).chain(suite).flat_map(|mir| {
                mir.bodies
                    .iter()
                    .chain(mir.closures.iter().filter_map(
                        |((closure, _), body)| match closure.owner {
                            ClosureOwner::Function(f) => Some((f, body)),
                            ClosureOwner::Const(_) => None,
                        },
                    ))
            });
        for (f, body) in bodies {
            for block in body.blocks.values() {
                match &block.terminator.kind {
                    TerminatorKind::Drop { place, .. } => {
                        drops.own.entry(f).or_default().extend(parameters(
                            items,
                            body.place_ty(place, sigs),
                            false,
                        ));
                    }
                    TerminatorKind::Call {
                        func, generic_args, ..
                    } => edges.push((f, *func, *generic_args)),
                    TerminatorKind::CallIndirect { args, .. } => {
                        for arg in args {
                            drops.own.entry(f).or_default().extend(parameters(
                                items,
                                body.operand_ty(arg, sigs),
                                false,
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        loop {
            let mut changed = false;
            for &(owner, callee, args) in &edges {
                let mut inherited = DropParameters::default();
                if let Some(dropped) = drops.get(callee) {
                    for (indices, projected) in
                        [(&dropped.owned, false), (&dropped.projected, true)]
                    {
                        for &index in indices {
                            if let Some(&ty) = args.get(index as usize) {
                                inherited.extend(parameters(items, ty, projected));
                            }
                        }
                    }
                }
                changed |= drops.own.entry(owner).or_default().extend(inherited);
            }
            if !changed {
                return drops;
            }
        }
    }

    /// Stores the result for every function of a suite being staged.
    pub(crate) fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        let sorted = |indices: &FxHashSet<u32>| {
            let mut indices: Vec<_> = indices.iter().copied().collect();
            indices.sort_unstable();
            indices
        };
        let mut rows: Vec<_> = self
            .own
            .iter()
            .filter(|(_, drops)| !drops.owned.is_empty() || !drops.projected.is_empty())
            .collect();
        rows.sort_unstable_by_key(|&(id, _)| *id);
        rows.len().encode(e)?;
        for (id, drops) in rows {
            id.encode(e)?;
            sorted(&drops.owned).encode(e)?;
            sorted(&drops.projected).encode(e)?;
        }
        Ok(())
    }
}

pub(crate) fn decode(d: &mut Decoder<'_>) -> Result<DropTable, Error> {
    let count = d.length()?;
    let mut table = DropTable::default();
    for _ in 0..count {
        let id = FunctionId::decode(d)?;
        let owned = Vec::<u32>::decode(d)?.into_iter().collect();
        let projected = Vec::<u32>::decode(d)?.into_iter().collect();
        table.insert(id, DropParameters { owned, projected });
    }
    Ok(table)
}

fn parameters(items: &ItemTree, ty: Ty, projected: bool) -> DropParameters {
    let mut result = DropParameters::default();
    let mut pending = vec![(ty, projected)];
    let mut seen = FxHashSet::default();
    while let Some((ty, mut projected)) = pending.pop() {
        if !ty.has_params() || !seen.insert((ty, projected)) {
            continue;
        }
        projected |= matches!(ty.kind(), TyKind::Alias(_) | TyKind::Opaque(_));
        match ty.kind() {
            TyKind::Param(p) => {
                if projected {
                    result.projected.insert(p.index);
                } else {
                    result.owned.insert(p.index);
                }
            }
            _ if projected => pending.extend(ty.children().map(|ty| (ty, true))),
            TyKind::Ref(..) | TyKind::RawPtr(..) | TyKind::FnDef(_) | TyKind::FnPtr(_) => {}
            TyKind::Adt(adt, _)
                if flux_solve::is_lang_struct(items, adt.strukt, "manually_drop")
                    || flux_solve::is_lang_struct(items, adt.strukt, "phantom_data") => {}
            TyKind::Closure(_, args) => pending.extend(
                flux_ty::ClosureArgs::split(args)
                    .upvar_types()
                    .iter()
                    .map(|&ty| (ty, false)),
            ),
            _ => pending.extend(ty.children().map(|ty| (ty, false))),
        }
    }
    result
}
