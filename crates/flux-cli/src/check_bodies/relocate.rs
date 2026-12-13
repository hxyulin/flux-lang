//! Source coordinates for an isolated edit of a retained build.

use super::*;
use crate::flib_build::check_delta::{SourceEdit, ordinary_syntax};
use flux_hir::{ItemTree, Owner};
use flux_ty::regions::{LifetimeName, RegionSigs};

pub(super) struct Relocation {
    pub(super) function: FunctionId,
    file: FileId,
    edit: SourceEdit,
}

#[derive(Default)]
pub(super) struct RelocatedMir {
    pub functions: std::collections::BTreeSet<FunctionId>,
    pub regions_changed: bool,
    pub closure_functions: std::collections::BTreeSet<FunctionId>,
}

impl Relocation {
    pub(super) fn keeps_interface_locations(
        &self,
        items: &ItemTree,
        ends: &[(FileId, u32)],
    ) -> bool {
        ends.iter()
            .all(|&(file, end)| !self.in_file(items, file) || !self.touches(end))
    }

    pub(super) fn keeps_locations(&self, code: &flux_codegen::LibraryCode) -> bool {
        // An earlier caller location still points into the identical prefix.
        !code.uses_locations_at_or_after(self.file, self.edit.start as u32)
    }

    pub(super) fn prove(
        baseline: &CheckedBuild,
        hir: &Hir,
        indices: &CrateIndices,
        previous: &Snapshot,
    ) -> Option<Self> {
        let items = &hir.items;
        let local = &items.crates[items.main_crate().0 as usize];
        // Packaged crates keep their type identity across a source edit.
        local.package.as_ref()?;
        let mut changed_files = baseline.sources.iter().filter(|(id, source)| {
            items
                .files
                .get(id)
                .is_none_or(|other| other.text() != source.text())
        });
        let (file, source) = changed_files.next()?;
        let file = *file;
        let current = items.files.get(&file)?;
        if changed_files.next().is_some()
            || current.expansion_of.is_some()
            || current.parse.root().text_range().start() != 0
            || source.expansion_of.is_some()
            || source.parse.root().text_range().start() != 0
        {
            return None;
        }
        let edit = SourceEdit::between(source.text(), current.text())?;
        let (function, new) = hir.bodies.iter().find_map(|(id, _)| {
            let data = &items.functions[id];
            if data.loc.file != file || !edit.inside_new(data.item_range) {
                return None;
            }
            let syntax = AstFn::cast(current.parse.tree().node(data.node))?;
            edit.inside_new(syntax.body()?.syntax().text_range())
                .then_some((id, syntax))
        })?;
        let new_range = new.syntax().text_range();
        let old = source
            .parse
            .root()
            .descendants()
            .filter_map(AstFn::cast)
            .find(|old| edit.resize(old.syntax().text_range()) == Some(new_range))?;
        if edit.resize(old.body()?.syntax().text_range()) != Some(new.body()?.syntax().text_range())
            || !ordinary_syntax(old)
            || !ordinary_syntax(new)
        {
            return None;
        }
        let moved = Self {
            function,
            file,
            edit,
        };
        // The declaration context and the text of all other bodies match.
        // A body in another file must still have its original mapped spans.
        if hir.bodies.iter().any(|(id, body)| {
            if id == function {
                return false;
            }
            let other = &items.functions[id];
            if moved.in_file(items, other.loc.file) {
                other.item_range.start() < new_range.end()
                    && new_range.start() < other.item_range.end()
            } else {
                !previous.functions.shares(id, &hir.bodies)
                    && previous.functions.get(id) != Some(body)
            }
        }) {
            return None;
        }
        // These inputs can supply values to other bodies, including during
        // later constant evaluation in a dependent crate.
        if local
            .last_observed_source_position(file)
            .is_some_and(|offset| moved.touches(offset))
            || indices.consts.iter().any(|&id| {
                let constant = &items.consts[flux_hir::ConstId::from_raw(id)];
                constant.has_body
                    && moved.in_file(items, constant.loc.file)
                    && moved.touches(constant.item_range.end())
            })
            || indices.functions.iter().any(|&id| {
                let function = &items.functions[FunctionId::from_raw(id)];
                function.has_body
                    && (function.is_const || function.const_unstable)
                    && moved.in_file(items, function.loc.file)
                    && moved.touches(function.item_range.end())
            })
        {
            return None;
        }
        Some(moved)
    }

    fn in_file(&self, items: &ItemTree, file: FileId) -> bool {
        items.real_file(file) == self.file
    }

    fn touches(&self, offset: u32) -> bool {
        offset as usize >= self.edit.start
    }

    pub(super) fn apply(
        &self,
        hir: &Hir,
        indices: &CrateIndices,
        build: &mut CheckedBuild,
        declarations: &mut CheckedDeclarations,
    ) -> Option<RelocatedMir> {
        let items = &hir.items;
        let regions_changed =
            self.relocate_regions(items, indices, &mut build.typed.sigs.regions)?;
        self.relocate_regions(
            items,
            indices,
            &mut Arc::make_mut(declarations.signatures.as_mut()?).regions,
        )?;
        let shift = |range| self.edit.relocate(range);
        let relocate = |body: &mut flux_mir::Body, function: &Function| {
            // Promotion folds pure expressions and reads the checked const
            // inputs covered by the source proof. Inline constants may call
            // other functions with the moved caller position.
            if self.touches(function.item_range.end()) && !body.inline_constants.is_empty() {
                return None;
            }
            let changed = std::cell::Cell::new(false);
            body.relocate_source_ranges(&|range| {
                let moved = shift(range)?;
                changed.set(changed.get() || range != moved);
                Some(moved)
            })?;
            Some(changed.get())
        };
        let mut changed = std::collections::BTreeSet::new();
        for &raw in &indices.functions {
            let id = FunctionId::from_raw(raw);
            let function = &items.functions[id];
            if id != self.function
                && self.in_file(items, function.loc.file)
                && let Some(body) = build.mir.bodies.get_mut(id)
                && relocate(body, function)?
            {
                changed.insert(id);
            }
        }
        let mut closure_functions = std::collections::BTreeSet::new();
        for ((closure, _), body) in &mut build.mir.closures {
            if let ClosureOwner::Function(id) = closure.owner
                && id != self.function
                && self.in_file(items, items.functions[id].loc.file)
                && relocate(body, &items.functions[id])?
            {
                closure_functions.insert(id);
            }
        }
        // Constants with source after the edit were excluded by the proof.
        Some(RelocatedMir {
            functions: changed,
            regions_changed,
            closure_functions,
        })
    }

    fn relocate_regions(
        &self,
        items: &ItemTree,
        indices: &CrateIndices,
        regions: &mut RegionSigs,
    ) -> Option<bool> {
        let mut changed = false;
        let mut names = |names: &mut [LifetimeName]| {
            for name in names {
                let range = self.edit.relocate(name.range)?;
                changed |= range != name.range;
                name.range = range;
            }
            Some(())
        };
        for &raw in &indices.functions {
            let id = FunctionId::from_raw(raw);
            let function = &items.functions[id];
            let owner_file = match function.owner {
                Some(Owner::Impl(id)) => items.impls[id].file,
                Some(Owner::Trait(id)) => items.traits[id].loc.file,
                None => function.loc.file,
            };
            let owner_moves = self.in_file(items, owner_file);
            let function_moves = self.in_file(items, function.loc.file);
            if (owner_moves || function_moves)
                && let Some(row) = regions.fns.get_mut(id)
            {
                let (owner, function) = row.names.split_at_mut_checked(row.owner as usize)?;
                if owner_moves {
                    names(owner)?;
                }
                if function_moves {
                    names(function)?;
                }
            }
        }
        for &raw in &indices.impls {
            let id = flux_hir::ImplId::from_raw(raw);
            if self.in_file(items, items.impls[id].file)
                && let Some(row) = regions.impls.get_mut(id)
            {
                names(&mut row.names)?;
                for (_, family) in &mut row.families {
                    names(&mut family.names)?;
                }
            }
        }
        for &raw in &indices.traits {
            let id = flux_hir::TraitId::from_raw(raw);
            if self.in_file(items, items.traits[id].loc.file)
                && let Some(row) = regions.traits.get_mut(id)
            {
                names(&mut row.names)?;
                for (_, family) in &mut row.families {
                    names(&mut family.names)?;
                }
            }
        }
        Some(changed)
    }
}
