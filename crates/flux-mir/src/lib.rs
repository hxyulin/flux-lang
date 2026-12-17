//! MIR: each function as a control-flow graph of basic blocks over locals.
//!
//! MIR is where Rust's runtime semantics become explicit, so later stages
//! (code generation, and borrow checking once there are references) need
//! not know about expressions:
//!
//! - Arithmetic wraps, as rustc does with overflow checks off, and shift
//!   amounts are masked to the type's width ([`BinOp::Shl`]).
//! - Division and remainder are preceded by an [`TerminatorKind::Assert`]
//!   that the divisor is not zero and, for signed types, that the division
//!   is not `MIN / -1`; rustc checks these even in release builds.
//! - `&&` and `||` are control flow; reads of a local are copied into a
//!   temporary first, so later operands cannot change them.
//! - Values are read from [`Place`]s, a local and a path of fields and
//!   dereferences into it, either copied or moved ([`Operand`]); tuples,
//!   structs and enums are built whole ([`Rvalue::Aggregate`]), and
//!   references by borrowing a place ([`Rvalue::Ref`]). An enum's fields
//!   are those of one of its variants, a [`ProjectionElem::Downcast`]
//!   away, and which one it holds is its discriminant
//!   ([`Rvalue::Discriminant`]).
//! - `match`, `if let` and `let`-`else` test the parts of a place their
//!   patterns look at, in order, and bind once the whole pattern (and an
//!   arm's guard) matched. Method calls are calls with
//!   the receiver's auto-dereferences and auto-borrow explicit.
//! - A block's bindings die at its end ([`StatementKind::StorageDead`]).
//! - Values are dropped ([`TerminatorKind::Drop`]) where their scope
//!   ends, bindings at the end of their block in reverse order and
//!   temporaries at the end of their statement, and before a place is
//!   overwritten. [`drops`] removes the drops of values moved out and
//!   makes those of values that may have been conditional, on *drop
//!   flags*; code generation expands each into calls of `Drop::drop`.
//!
//! [`build`] turns a type-checked body into MIR, and two passes check it
//! as rustc's borrow checker does: [`init`], that every place is
//! initialized, and not moved out of, before it is read, and that
//! immutable locals are assigned once; and [`borrowck`], that borrows do
//! not conflict with other uses of what they borrow.

mod alignment;
mod auto_traits;
pub use auto_traits::coroutine_owners;
mod bitset;
pub mod borrowck;
mod build;
mod comparison;
mod coroutine;
mod decide;
pub mod drop_parameters;
pub mod drops;
pub mod eval;
pub mod flib;
pub mod foreign;
pub mod imported;
pub mod init;
pub mod inline;
mod inline_consts;
mod interval;
pub mod layout;
mod lens;
mod library;
pub mod lint;
pub mod mono;
mod pretty;
mod projection;
mod simplify;
mod switches;
mod transmute;
pub use projection::Projection;
pub mod validate;
mod variants;
mod visit;
pub mod vtable;

use std::sync::Arc;

use flux_arena::{Arena, ArenaMap, Idx};
use flux_hir::{FunctionId, StructId};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use flux_ty::{ClosureId, ClosureKind, GenericArgs, IntTy, Mutability, Signatures, Ty, TyKind};

/// The discriminants of the enums whose discriminants are not all
/// literals ([`flux_hir::Discriminant::Const`]), evaluated, as bits:
/// what [`discriminant_bits`] needs for them.
pub type Discriminants = flux_arena::ArenaMap<flux_hir::Struct, Box<[u128]>>;

/// The discriminant of variant `variant` of enum `strukt`, as the bits
/// [`TerminatorKind::SwitchInt`] compares: of the type
/// [`flux_ty::discriminant_ty`] gives, which [`Rvalue::Discriminant`]
/// has. `None` for one that is not a literal's and is not in
/// `discriminants`, whose evaluation failed or did not happen.
pub fn discriminant_bits(
    items: &flux_hir::ItemTree,
    discriminants: &Discriminants,
    strukt: StructId,
    variant: u32,
) -> Option<u128> {
    let Some(variants) = items.structs[strukt].variants.as_ref() else {
        return Some(0);
    };
    match variants[variant as usize].discriminant {
        flux_hir::Discriminant::Value(value) => {
            match Constant::int(value, flux_ty::discriminant_ty(items, strukt)) {
                Constant::Int { bits, .. } => Some(bits),
                _ => unreachable!("an integer constant"),
            }
        }
        flux_hir::Discriminant::Const { .. } => discriminants
            .get(strukt)
            .map(|values| values[variant as usize]),
    }
}

pub use build::{
    CheckedFunction, build, build_closure_with_panic_strategy, build_file, build_file_from,
    build_file_from_owned, build_file_from_owned_with_panic_strategy,
    build_file_from_owned_with_workers, build_file_from_with_panic_strategy,
    build_file_with_panic_strategy, build_file_with_roots,
    build_file_with_roots_and_panic_strategy, build_local_file_from_with_workers,
    build_local_file_reusing, build_with_panic_strategy, check_clean_bodies,
    check_clean_bodies_from, check_isolated_function, checked_isolated_function,
    closure_shims_with_panic_strategy,
};
pub use lens::{check_file, check_file_from, check_file_from_with_workers};

pub type Local = Idx<LocalDecl>;
pub type BasicBlock = Idx<BasicBlockData>;

/// A function's MIR.
#[derive(Debug, Clone)]
pub struct Body {
    /// `_0` is the return value, then one local per parameter, then the
    /// user's bindings and temporaries.
    pub locals: Arena<LocalDecl>,
    /// Type-only locals for written local lifetime annotations. They have no
    /// storage or runtime operations; region checking relates their projections
    /// to the initializer and bindings, including bindings assigned later.
    pub region_annotations: Vec<(Local, Box<[flux_ty::regions::Region]>, TextRange)>,
    /// Covariant initializer-to-annotation and invariant annotation-to-binding
    /// relations. The latter keep later writes subject to the annotation.
    pub region_relations: Vec<(Place, Place, flux_ty::regions::Variance, TextRange)>,
    /// Written type-argument regions at direct calls, in the caller's environment.
    pub call_regions: ArenaMap<BasicBlockData, flux_ty::regions::TypeArgRegions>,
    /// Callable places whose function-item regions supply a direct call.
    pub item_callees: ArenaMap<BasicBlockData, Place>,
    /// Function-item locals whose regions supply a pointer reification.
    pub item_reifications: ArenaMap<LocalDecl, Local>,
    /// Owner argument regions for function reification and trait constant values.
    /// Each key names a dedicated temporary written once by the operand.
    pub operand_type_args: ArenaMap<LocalDecl, flux_ty::regions::TypeArgRegions>,
    pub blocks: Arena<BasicBlockData>,
    pub param_count: usize,
    /// The bytes of each C string constant, without the terminating NUL;
    /// [`Constant::CStr`] indexes this.
    pub c_strings: Vec<Box<[u8]>>,
    /// `core`'s code, which the overflow lints leave alone.
    pub in_core: bool,
    /// Its arithmetic is checked for overflow during constant evaluation
    /// when its caller's is (`#[rustc_inherit_overflow_checks]`). Other
    /// functions' wrap, as flux compiles them with overflow checks off;
    /// constants' are always checked, and so are inline constants' with
    /// this, which those of promoted borrows do not have.
    pub inherits_overflow_checks: bool,
    /// The drops reached by normal control flow that may find a value, with where it was made
    /// and the type of the place dropped, before [`drops`] split or
    /// guarded them: what E0493 reports in a constant or `const fn`,
    /// which may not drop anything whose `drop` runs code, even part of
    /// it. Unwind-only drops never execute during constant evaluation.
    pub live_drops: Vec<(TextRange, Ty)>,
    /// What [`init`] found, before drop elaboration added the tests of
    /// the variants enums hold to drop what they still hold, as rustc
    /// checks before elaborating drops.
    pub init_errors: Vec<flux_hir::Diagnostic>,
    /// A closure's body's: its kind and what it captures, through `_1`.
    pub upvars: Option<Upvars>,
    /// The borrows that capture places for closures, identified by their
    /// destination temporaries, which survive drop-block merging.
    pub capture_uses: Vec<CaptureUse>,
    /// The function whose body (or closure in its body) this is: whose
    /// signature and bounds it has.
    pub owner: Option<FunctionId>,
    /// The constant whose initializer or closure needs its impl environment.
    pub constant_owner: Option<flux_hir::ConstId>,
    /// The values [`Constant::Promoted`] refers to.
    pub promoted: Vec<eval::Value>,
    /// Closed inline constants, evaluated independently of runtime locals.
    pub inline_constants: Vec<Body>,
    /// Code that type checking should have ruled out, which building
    /// lowered to `unreachable`: what and where. Expected only where the
    /// program has errors; anywhere else, a bug in flux, which
    /// [`build_file`] reports.
    pub bugs: Vec<(TextRange, &'static str)>,
    /// Where the method's name starts in each method call, by the block
    /// the call ends: where rustc's `#[track_caller]` locations point.
    pub fn_spans: rustc_hash::FxHashMap<BasicBlock, u32>,
}

impl Body {
    /// Moves the spans of a checked body to a new revision of its file.
    /// The caller can discard the body on failure after a partial move.
    pub fn relocate_source_ranges(
        &mut self,
        relocate: &dyn Fn(TextRange) -> Option<TextRange>,
    ) -> Option<()> {
        if !self.init_errors.is_empty() || !self.bugs.is_empty() {
            return None;
        }
        for (_, _, range) in &mut self.region_annotations {
            *range = relocate(*range)?;
        }
        for (_, _, _, range) in &mut self.region_relations {
            *range = relocate(*range)?;
        }
        for block in self.blocks.values_mut() {
            block.terminator.range = relocate(block.terminator.range)?;
            for statement in &mut block.statements {
                statement.range = relocate(statement.range)?;
            }
        }
        for (range, _) in &mut self.live_drops {
            *range = relocate(*range)?;
        }
        for capture in &mut self.capture_uses {
            capture.range = relocate(capture.range)?;
        }
        for span in self.fn_spans.values_mut() {
            *span = relocate(TextRange::empty(*span))?.start();
        }
        for body in &mut self.inline_constants {
            body.relocate_source_ranges(relocate)?;
        }
        Some(())
    }

    /// Whether this body requires exceptional control-flow lowering.
    pub fn has_unwind(&self) -> bool {
        self.blocks.values().any(|block| {
            block.terminator.unwind != UnwindAction::Unreachable
                || matches!(
                    block.terminator.kind,
                    TerminatorKind::UnwindResume | TerminatorKind::UnwindTerminate
                )
        })
    }
    /// Clears borrow-checking metadata no longer needed after MIR checking.
    pub(crate) fn strip_borrowck_metadata(&mut self) {
        self.region_annotations.clear();
        self.region_annotations.shrink_to_fit();
        self.region_relations.clear();
        self.region_relations.shrink_to_fit();
        self.call_regions = ArenaMap::new();
        self.item_callees = ArenaMap::new();
        self.item_reifications = ArenaMap::new();
        self.operand_type_args = ArenaMap::new();
        self.live_drops.clear();
        self.live_drops.shrink_to_fit();
        self.capture_uses.clear();
        self.capture_uses.shrink_to_fit();
        for constant in &mut self.inline_constants {
            constant.strip_borrowck_metadata();
        }
    }

    /// Make unreachable blocks inert without changing block indices.
    pub(crate) fn discard_unreachable(&mut self) {
        if self.blocks.is_empty() {
            return;
        }
        let mut reached = vec![false; self.blocks.len()];
        let mut pending = vec![Body::entry()];
        while let Some(block) = pending.pop() {
            if std::mem::replace(&mut reached[block.index()], true) {
                continue;
            }
            pending.extend(self.blocks[block].terminator.successors());
        }
        for (index, data) in self.blocks.values_mut().enumerate() {
            let block = BasicBlock::from_raw(index as u32);
            if !reached[index] {
                for statement in &data.statements {
                    if let StatementKind::Assign(dest, _) = &statement.kind
                        && dest.projection.is_empty()
                    {
                        self.operand_type_args.remove(dest.local);
                        self.item_reifications.remove(dest.local);
                    }
                }
                data.statements.clear();
                data.terminator.kind = TerminatorKind::Unreachable;
                data.terminator.unwind = UnwindAction::Unreachable;
                self.call_regions.remove(block);
                self.item_callees.remove(block);
                self.fn_spans.remove(&block);
            }
        }
    }
}

/// The source use that introduced a closure's capture borrow.
#[derive(Debug, Clone, Copy)]
pub struct CaptureUse {
    pub local: Local,
    pub range: TextRange,
    pub assigned: bool,
    pub unique: bool,
}

/// What a closure's body captures, for messages and for what it may
/// change: each captured place is a field of `self` (`_1`, through a
/// reference unless the closure is `FnOnce`), itself a reference to the
/// place unless captured by value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upvars {
    pub kind: ClosureKind,
    /// Each captured place as written: `x`, `s.a`.
    pub names: Vec<String>,
    /// Captured by reference.
    pub by_ref: Vec<bool>,
    /// Captured by value from a `mut` binding (or a place in one), so
    /// that the closure may change it.
    pub mutable: Vec<bool>,
    /// A parameter's written type has a reference, whose lifetime is
    /// the closure's own (higher-ranked), as in rustc: what it is
    /// given there may not outlive the call. Not where its signature
    /// follows from a bound, whose lifetimes it then has.
    pub annotated_refs: bool,
    /// Parameter slots named by the enclosing scope or left to inference.
    pub fixed_args: Vec<u32>,
}

impl Upvars {
    /// The upvar `place` is in, and how many of its projections lead
    /// to it, if it is in one.
    pub fn of(&self, place: &Place) -> Option<(usize, usize)> {
        if place.local != Local::from_raw(1) {
            return None;
        }
        let p = &place.projection;
        let (field, len) = match (self.kind, p.first(), p.get(1)) {
            (ClosureKind::FnOnce, Some(&ProjectionElem::Field(i)), _) => (i as usize, 1),
            (_, Some(ProjectionElem::Deref), Some(&ProjectionElem::Field(i))) => (i as usize, 2),
            _ => return None,
        };
        let by_ref = *self.by_ref.get(field)?;
        if by_ref {
            (p.get(len) == Some(&ProjectionElem::Deref)).then_some((field, len + 1))
        } else {
            Some((field, len))
        }
    }
}

impl Body {
    pub const RETURN: Local = Local::from_raw(0);

    pub fn entry() -> BasicBlock {
        BasicBlock::from_raw(0)
    }

    /// A body without locals or blocks, of `owner`.
    pub(crate) fn empty(owner: Option<FunctionId>) -> Body {
        Body {
            locals: Arena::new(),
            call_regions: ArenaMap::new(),
            item_callees: Default::default(),
            item_reifications: Default::default(),
            operand_type_args: ArenaMap::new(),
            region_annotations: Vec::new(),
            region_relations: Vec::new(),
            blocks: Arena::new(),
            param_count: 0,
            c_strings: Vec::new(),
            in_core: false,
            inherits_overflow_checks: false,
            live_drops: Vec::new(),
            init_errors: Vec::new(),
            upvars: None,
            capture_uses: Vec::new(),
            owner,
            constant_owner: None,
            promoted: Vec::new(),
            inline_constants: Vec::new(),
            bugs: Vec::new(),
            fn_spans: Default::default(),
        }
    }

    /// The locals holding the parameters, in order.
    pub fn params(&self) -> impl Iterator<Item = Local> {
        (1..=self.param_count as u32).map(Local::from_raw)
    }

    pub fn is_param(&self, local: Local) -> bool {
        (1..=self.param_count).contains(&local.index())
    }

    pub fn place_ty(&self, place: &Place, sigs: &Signatures) -> Ty {
        PlaceTy::from(self.locals[place.local].ty).project_path(
            &place.projection,
            sigs,
            std::convert::identity,
        )
    }

    pub fn operand_ty(&self, operand: &Operand, sigs: &Signatures) -> Ty {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.place_ty(place, sigs),
            Operand::Const(constant) => constant.ty(),
        }
    }
}

/// `place` as rustc writes it in messages: `s.inner.0`, `*r`, and `r.a`
/// for a field behind a reference.
pub fn place_name(
    body: &Body,
    items: &flux_hir::ItemTree,
    sigs: &Signatures,
    place: &Place,
) -> String {
    let mut text = match body.locals[place.local].kind {
        LocalKind::User { name, .. } => name.to_string(),
        LocalKind::Static(id) => items.consts[id]
            .name
            .map_or("_".to_owned(), |n| n.to_string()),
        _ => format!("_{}", place.local.index()),
    };
    let mut ty = PlaceTy::from(body.locals[place.local].ty);
    // In a closure, a captured place is named as it is outside.
    let mut skip = 0;
    if let Some(upvars) = &body.upvars
        && let Some((field, len)) = upvars.of(place)
    {
        text = upvars.names[field].clone();
        for &elem in &place.projection[..len] {
            ty = ty.project(elem, sigs);
        }
        skip = len;
    }
    for (i, &elem) in place.projection.iter().enumerate().skip(skip) {
        // A static is named by itself, not the address it is used through.
        if i == 0 && matches!(body.locals[place.local].kind, LocalKind::Static(_)) {
            ty = ty.project(elem, sigs);
            continue;
        }
        match elem {
            // A field or element of a reference's target is written as if
            // the reference were the struct or array: `r.a`, `s[_]`, and
            // through a reference to it: `r.a` for `(**r).a`.
            ProjectionElem::Deref | ProjectionElem::BoxDeref
                if matches!(
                    place.projection[i + 1..]
                        .iter()
                        .find(|e| !matches!(e, ProjectionElem::Deref | ProjectionElem::BoxDeref)),
                    Some(
                        ProjectionElem::Field(_)
                            | ProjectionElem::Index(_)
                            | ProjectionElem::ConstantIndex { .. }
                            | ProjectionElem::Subslice { .. }
                    )
                ) => {}
            ProjectionElem::Index(_) => text = format!("{text}[_]"),
            // As rustc writes a slice pattern's elements and rest.
            ProjectionElem::ConstantIndex { .. } | ProjectionElem::Subslice { .. } => {
                text = format!("{text}[..]")
            }
            ProjectionElem::Deref | ProjectionElem::BoxDeref => text = format!("*{text}"),
            // rustc names a variant's field as if it were the enum's:
            // `o.0` for `(o as Some).0`.
            ProjectionElem::Downcast(_) => {}
            ProjectionElem::Field(field) => match ty.ty.kind() {
                TyKind::Adt(adt, _) => {
                    let variant = items.structs[adt.strukt].variant(ty.variant.unwrap_or(0));
                    let name = variant.fields[field as usize].name;
                    text = format!("{text}.{name}");
                }
                _ => text = format!("{text}.{field}"),
            },
        }
        ty = ty.project(elem, sigs);
    }
    text
}

/// The type of a place, and the variant of it a [`ProjectionElem::Downcast`]
/// chose, whose fields its fields are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceTy {
    pub ty: Ty,
    pub variant: Option<u32>,
}

impl From<Ty> for PlaceTy {
    fn from(ty: Ty) -> PlaceTy {
        PlaceTy { ty, variant: None }
    }
}

impl PlaceTy {
    /// A projection can expose an associated type that the next projection
    /// needs in its normalized form.
    pub(crate) fn project_path(
        self,
        path: &[ProjectionElem],
        sigs: &Signatures,
        normalize: impl Fn(Ty) -> Ty,
    ) -> Ty {
        path.iter()
            .fold(self, |ty, &elem| {
                let mut projected = ty.project(elem, sigs);
                if projected.ty.has_aliases() {
                    projected.ty = normalize(projected.ty);
                }
                projected
            })
            .ty
    }

    /// The type of `elem` of a place of this type.
    pub fn project(self, elem: ProjectionElem, sigs: &Signatures) -> PlaceTy {
        let ty = match (elem, self.ty.kind()) {
            (ProjectionElem::Downcast(variant), _) => {
                return PlaceTy {
                    ty: self.ty,
                    variant: Some(variant),
                };
            }
            (ProjectionElem::Field(field), _) => {
                flux_solve::variant_fields(sigs, self.ty, self.variant.unwrap_or(0))
                    .and_then(|fields| fields.get(field as usize).copied())
                    .unwrap_or(Ty::ERROR)
            }
            (ProjectionElem::Deref, TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee)) => {
                pointee
            }
            (ProjectionElem::Deref, _) => Ty::ERROR,
            (ProjectionElem::BoxDeref, _) => flux_solve::box_pointee(self.ty).unwrap_or(Ty::ERROR),
            (
                ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. },
                TyKind::Array(elem, _) | TyKind::Slice(elem),
            ) => elem,
            (ProjectionElem::Subslice { from, to, .. }, TyKind::Array(elem, _)) => {
                Ty::array_of(elem, Ty::usize_value(u64::from(to.saturating_sub(from))))
            }
            (ProjectionElem::Subslice { .. }, TyKind::Slice(_)) => self.ty,
            (
                ProjectionElem::Index(_)
                | ProjectionElem::ConstantIndex { .. }
                | ProjectionElem::Subslice { .. },
                _,
            ) => Ty::ERROR,
        };
        PlaceTy::from(ty)
    }
}

/// A local, or a part of one or of what it points to: `_1`, `_1.0.2`,
/// `(*_1).0`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    pub local: Local,
    /// Outermost first.
    pub projection: Projection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectionElem {
    /// A field of a tuple or struct, or of the variant before it, by
    /// index.
    Field(u32),
    /// What a reference or raw pointer points to.
    Deref,
    /// What a `Box` holds: through its pointer, but owned as a field
    /// is, so moved out of and borrowed as the box is.
    BoxDeref,
    /// An enum as its variant with this index, which it holds: `(e as
    /// Some)`. Only its fields are places.
    Downcast(u32),
    /// The element of an array or slice at the index in this local, a
    /// `usize` checked against the length first: `_1[_2]`.
    Index(Local),
    /// The element `offset` from the start, or with `from_end` from the
    /// end (`offset` 1 is the last), of an array or slice at least
    /// `min_length` long: what a slice pattern's elements are, as
    /// rustc's. Elements at different constant indices are different
    /// places.
    ConstantIndex {
        offset: u32,
        min_length: u32,
        from_end: bool,
    },
    /// The elements `from..to` of an array, or with `from_end`,
    /// `from..len - to` of a slice: what `rest @ ..` binds.
    Subslice { from: u32, to: u32, from_end: bool },
}

impl Place {
    pub fn field(&self, index: u32) -> Place {
        self.project(ProjectionElem::Field(index))
    }

    pub fn downcast(&self, variant: u32) -> Place {
        self.project(ProjectionElem::Downcast(variant))
    }

    pub fn deref(&self) -> Place {
        self.project(ProjectionElem::Deref)
    }

    /// `*self`, of a value of type `ty`: a `Box`'s contents, or what a
    /// pointer points to.
    pub fn deref_of(&self, ty: Ty) -> Place {
        if flux_solve::box_pointee(ty).is_some() {
            self.project(ProjectionElem::BoxDeref)
        } else {
            self.project(ProjectionElem::Deref)
        }
    }

    pub fn index(&self, local: Local) -> Place {
        self.project(ProjectionElem::Index(local))
    }

    /// The locals the place's indices are in.
    pub fn index_locals(&self) -> impl Iterator<Item = Local> + '_ {
        self.projection.iter().filter_map(|elem| match elem {
            ProjectionElem::Index(local) => Some(*local),
            _ => None,
        })
    }

    pub fn project(&self, elem: ProjectionElem) -> Place {
        Place {
            local: self.local,
            projection: self.projection.appended(elem),
        }
    }

    /// Whether the place is behind a pointer.
    pub fn has_deref(&self) -> bool {
        self.projection.contains(&ProjectionElem::Deref)
    }
}

impl From<Local> for Place {
    fn from(local: Local) -> Place {
        Place {
            local,
            projection: Projection::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalDecl {
    pub ty: Ty,
    pub kind: LocalKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalKind {
    Return,
    /// A parameter whose pattern is not a single binding.
    Param,
    /// A binding, of a `let` or a parameter.
    User {
        name: Symbol,
        mutable: bool,
    },
    Temp,
    /// A temporary holding the address of a static, which its uses go
    /// through: `(*_3).a` is the static's field `a`.
    Static(flux_hir::ConstId),
    /// A temporary holding the reference an overloaded index
    /// (`Index::index`) or dereference (`Deref::deref`) of a `ty`
    /// returns, which the place it denotes is behind.
    Overloaded {
        index: bool,
        ty: Ty,
    },
}

impl LocalKind {
    /// A temporary, of the builder's own or holding an overloaded
    /// place's reference.
    pub fn is_temp(self) -> bool {
        matches!(self, LocalKind::Temp | LocalKind::Overloaded { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicBlockData {
    pub statements: Vec<Statement>,
    pub terminator: Terminator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub kind: StatementKind,
    /// The source of the expression this came from.
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatementKind {
    Assign(Place, Rvalue),
    /// The local's scope ends: it can no longer be used or borrowed.
    StorageDead(Local),
    /// `let _ = place;`: names the place without reading it, which keeps
    /// the references it goes through alive.
    PlaceMention(Place),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rvalue {
    /// Replaces a raw pointer data address, retaining all metadata.
    WithAddr(Operand, Operand),
    /// A field path offset, evaluated after substituting generic arguments.
    OffsetOf(Ty, Box<[u32]>),
    Use(Operand),
    /// Opaque always-returning assembly. Tied outputs are returned as a tuple
    /// in operand order. Input-only operands have no result or writeback.
    /// Even unused results must retain this side effect.
    InlineAsm {
        template: Box<[flux_hir::AsmTemplatePiece]>,
        registers: Box<[flux_hir::AsmRegister]>,
        options: flux_hir::AsmOptions,
        inputs: Vec<Operand>,
    },
    BinaryOp(BinOp, Operand, Operand),
    UnaryOp(UnOp, Operand),
    /// An integer-to-integer or `bool`-to-integer cast: truncates, or
    /// extends by the source's signedness. Also `CStr::as_ptr`, a
    /// `&CStr` as the `*const c_char` it is.
    Cast(Operand, Ty),
    /// A tuple or struct from its fields, in declaration order.
    Aggregate(AggregateKind, Vec<Operand>),
    /// The discriminant of the enum in `place`, as an `isize`: the value
    /// of the variant it holds.
    Discriminant(Place),
    /// A shallow enum-tag read introduced only to select fields for drop.
    /// Unlike matching a value, it does not keep payload references live.
    DiscriminantForDrop(Place),
    /// `&place` or `&mut place`. A *two-phase* `&mut`, made for a method
    /// call's receiver, acts as a shared borrow until the call, so that
    /// the arguments may still read the place: `s.set(s.get())`.
    Ref {
        /// Raw addresses do not assert pointee alignment or validity.
        raw: bool,
        mutability: Mutability,
        place: Place,
        two_phase: bool,
    },
    /// The length of the array or slice at `place`, a `usize`. With
    /// `borrows`, for a call of `len`, the place is borrowed as `&self`
    /// is, so it conflicts with mutable borrows of it; without, for a
    /// bounds check, only the pointer a slice is behind is read.
    Len {
        place: Place,
        borrows: bool,
    },
    /// `[value; count]`: an array of `count` copies of `value`, `count`
    /// a constant of type `usize` ([`TyKind::Value`] once
    /// monomorphized).
    Repeat(Operand, Ty),
    /// A reference or raw pointer to an array, as one to a slice of its
    /// elements, of type `ty`: rustc's unsizing coercion.
    Unsize(Operand, Ty),
    /// The elements `start..end` of the slice a reference points to, as
    /// a reference of the same kind, unchecked: what `core`'s
    /// `subslice` intrinsics become once monomorphized, so only code
    /// generation sees it.
    Subslice {
        slice: Operand,
        start: Operand,
        end: Operand,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateKind {
    Tuple,
    /// An array of elements of this type, from its elements.
    Array(Ty),
    Struct(StructId),
    /// A union initialized through exactly this field.
    Union(StructId, u32),
    /// Variant `index` of an enum, from its fields.
    Variant(StructId, u32),
    /// A closure, from what it captures.
    Closure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    /// Reads a value of a `Copy` type.
    Copy(Place),
    /// Reads a value of another type, leaving the place uninitialized.
    Move(Place),
    Const(Constant),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constant {
    Float {
        bits: u64,
        ty: flux_ty::FloatTy,
    },
    /// An integer as its two's complement bits, truncated to `ty`'s width.
    Int {
        bits: u128,
        ty: IntTy,
    },
    Bool(bool),
    /// A `char`, held as its `u32` value.
    Char(char),
    Unit,
    /// The value of a function item's type ([`TyKind::FnDef`]), which
    /// has no size.
    FnItem(Ty),
    /// A `c"..."` literal: a pointer to NUL-terminated static bytes, the
    /// body's `c_strings[index]`.
    CStr(u32),
    /// The value of a constant item, of type `ty`, with generic
    /// arguments for its owner's parameters (`Self` first, for a
    /// trait's): which value it is follows once they are known.
    Item {
        id: flux_hir::ConstId,
        args: GenericArgs,
        ty: Ty,
    },
    /// A shared reference to a drop-free, immutable constant instance. Its
    /// allocation is materialized after generic arguments have been substituted.
    ItemRef {
        id: flux_hir::ConstId,
        args: GenericArgs,
        ty: Ty,
    },
    /// A pointer to a function, `function` with generic arguments
    /// `args`, of function pointer type `ty`: a function item coerced to
    /// one.
    Fn {
        function: FunctionId,
        args: GenericArgs,
        ty: Ty,
    },
    /// The address of static `id` or a promoted monomorphic constant item:
    /// `&T` for read-only storage and `*mut T` for a `static mut`.
    Static {
        id: flux_hir::ConstId,
        ty: Ty,
    },
    /// A reference, of type `ty`, to the body's `promoted[index]`: a
    /// constant expression borrowed (`&5`, `&[1, 2]`), which rustc
    /// *promotes* to a value in static memory that lives forever.
    Promoted {
        index: u32,
        ty: Ty,
    },
    /// The value of the body's independently evaluated inline constant.
    Inline {
        index: u32,
        ty: Ty,
    },
    /// A constant of the type system, of type `ty`: a const parameter
    /// (`N`), or an array's length that depends on one. Substituting
    /// generic arguments makes it an `Int`, `Bool` or `Char`
    /// ([`Constant::of_ty_const`]).
    TyConst {
        value: Ty,
        ty: Ty,
    },
}

impl Constant {
    pub fn ty(self) -> Ty {
        match self {
            Constant::Float { ty, .. } => Ty::float(ty),
            Constant::Int { ty, .. } => Ty::int(ty),
            Constant::Bool(_) => Ty::BOOL,
            Constant::Char(_) => Ty::CHAR,
            Constant::Unit => Ty::UNIT,
            Constant::FnItem(ty) => ty,
            Constant::CStr(_) => flux_ty::c_str_ref(),
            Constant::Item { ty, .. }
            | Constant::ItemRef { ty, .. }
            | Constant::Static { ty, .. }
            | Constant::Fn { ty, .. }
            | Constant::Promoted { ty, .. }
            | Constant::Inline { ty, .. }
            | Constant::TyConst { ty, .. } => ty,
        }
    }

    /// `value` as a constant of type `ty`.
    /// An integer constant's bits.
    pub fn int_bits(self) -> Option<u128> {
        match self {
            Constant::Int { bits, .. } => Some(bits),
            _ => None,
        }
    }

    /// The constant `value` of the type system, of type `ty`: its value
    /// if it is known.
    pub fn of_ty_const(value: Ty, ty: Ty) -> Constant {
        let Some(v) = value.as_value() else {
            return Constant::TyConst { value, ty };
        };
        match v.ty.kind() {
            TyKind::Int(int) => Constant::Int {
                bits: v.bits(),
                ty: int,
            },
            TyKind::Bool => Constant::Bool(v.bits() != 0),
            TyKind::Char => Constant::Char(char::from_u32(v.bits() as u32).unwrap_or('\0')),
            _ => Constant::TyConst { value, ty },
        }
    }

    pub fn int(value: i128, ty: IntTy) -> Constant {
        let bits = ty.bits();
        let mask = if bits == 128 {
            u128::MAX
        } else {
            (1u128 << bits) - 1
        };
        Constant::Int {
            bits: (value as u128) & mask,
            ty,
        }
    }
}

/// Binary operators on integers, and on `bool` for comparisons and the
/// bitwise operators. Both operands have the same type except for shifts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    /// Wrapping. The left operand may be a thin raw pointer, moved by a
    /// `usize` of bytes.
    Add,
    /// Wrapping, and moves pointers as `Add` does.
    Sub,
    /// Wrapping.
    Mul,
    /// Truncating; the divisor was checked.
    Div,
    /// The divisor was checked.
    Rem,
    /// The shift amount is masked to the left operand's width.
    Shl,
    /// Arithmetic for signed types, logical for unsigned; masked like
    /// `Shl`.
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnOp {
    /// Wrapping negation.
    Neg,
    /// Logical not for `bool`, bitwise not for integers.
    Not,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminator {
    pub kind: TerminatorKind,
    /// What happens if this operation unwinds. Normal successors belong to `kind`.
    pub unwind: UnwindAction,
    pub range: TextRange,
}

pub use flux_syntax::PanicStrategy;

/// The exceptional exit of a call, drop, or assertion.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UnwindAction {
    /// The operation cannot unwind, including calls compiled in abort mode.
    #[default]
    Unreachable,
    /// Propagate directly to the caller without local cleanup.
    Continue,
    /// Run local cleanup before resuming the exception.
    Cleanup(BasicBlock),
    /// Abort if an exception escapes, including a second panic during cleanup.
    Terminate,
}

impl Terminator {
    /// All local successors, with normal edges before the exceptional edge.
    pub fn successors(&self) -> impl Iterator<Item = BasicBlock> + '_ {
        self.kind.successors().chain(match self.unwind {
            UnwindAction::Cleanup(block) => Some(block),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminatorKind {
    Goto(BasicBlock),
    /// Jumps to the target whose value equals `discr`, else `otherwise`.
    SwitchInt {
        discr: Operand,
        targets: Vec<(u128, BasicBlock)>,
        otherwise: BasicBlock,
        /// `Some(e)` if `discr` is enum `e`'s discriminant and each
        /// target's value is the index of a variant of `e`, standing for
        /// its discriminant ([`discriminant_bits`]): discriminants other
        /// than literals are known only once constants are evaluated,
        /// which may need this body.
        variants: Option<StructId>,
    },
    /// Calls `func`, stores its result in `dest` and continues at
    /// `target`; `target` is `None` when `func` returns `!`.
    Call {
        func: FunctionId,
        /// `func`'s generic arguments, in terms of the caller's.
        generic_args: GenericArgs,
        args: Vec<Operand>,
        dest: Place,
        target: Option<BasicBlock>,
    },
    /// Calls the function `callee`, a function pointer, points to, as
    /// [`TerminatorKind::Call`] does.
    CallIndirect {
        callee: Operand,
        args: Vec<Operand>,
        dest: Place,
        target: Option<BasicBlock>,
    },
    /// Drops the value in `place`, if its type needs it: runs its
    /// `Drop` impl, then drops its fields in order. After [`drops`],
    /// the place is initialized here.
    Drop {
        place: Place,
        target: BasicBlock,
    },
    /// Continues at `target` if `cond` is `expected`; otherwise panics,
    /// following the containing terminator's exceptional action.
    Assert {
        cond: Operand,
        expected: bool,
        msg: AssertMessage,
        target: BasicBlock,
    },
    Return,
    /// Resume the exception whose cleanup is running in this frame.
    UnwindResume,
    /// Abort after an exception escapes a terminating cleanup boundary.
    UnwindTerminate,
    /// Never reached: code after something that diverges.
    Unreachable,
}

/// Why an assertion fails, with the operands of the operation it
/// guards, for constant evaluation's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssertMessage {
    DivisionByZero(Operand),
    RemainderByZero(Operand),
    DivisionOverflow(Operand, Operand),
    RemainderOverflow(Operand, Operand),
    /// An index past the end of an array or slice: the length, then the
    /// index.
    BoundsCheck {
        len: Operand,
        index: Operand,
    },
}

impl AssertMessage {
    /// The `#[lang]` name of `core`'s function that panics with the
    /// message, which code generation calls where the check fails.
    pub fn lang_fn(&self) -> &'static str {
        match self {
            AssertMessage::DivisionByZero(_) => "panic_const_div_by_zero",
            AssertMessage::RemainderByZero(_) => "panic_const_rem_by_zero",
            AssertMessage::DivisionOverflow(..) => "panic_const_div_overflow",
            AssertMessage::RemainderOverflow(..) => "panic_const_rem_overflow",
            AssertMessage::BoundsCheck { .. } => "panic_bounds_check",
        }
    }

    /// rustc's panic message.
    pub fn text(&self) -> &'static str {
        match self {
            AssertMessage::DivisionByZero(_) => "attempt to divide by zero",
            AssertMessage::RemainderByZero(_) => {
                "attempt to calculate the remainder with a divisor of zero"
            }
            AssertMessage::DivisionOverflow(..) => "attempt to divide with overflow",
            AssertMessage::RemainderOverflow(..) => {
                "attempt to calculate the remainder with overflow"
            }
            AssertMessage::BoundsCheck { .. } => "index out of bounds",
        }
    }
}

impl TerminatorKind {
    /// Normal local successors. Use [`Terminator::successors`] for all CFG edges.
    pub fn successors(&self) -> impl Iterator<Item = BasicBlock> + '_ {
        let (targets, last): (&[(u128, BasicBlock)], Option<BasicBlock>) = match self {
            Self::SwitchInt {
                targets, otherwise, ..
            } => (targets, Some(*otherwise)),
            Self::Goto(target) | Self::Assert { target, .. } | Self::Drop { target, .. } => {
                (&[], Some(*target))
            }
            Self::Call { target, .. } | Self::CallIndirect { target, .. } => (&[], *target),
            Self::Return | Self::UnwindResume | Self::UnwindTerminate | Self::Unreachable => {
                (&[], None)
            }
        };
        targets.iter().map(|&(_, block)| block).chain(last)
    }
}

/// Eager function bodies. Indexed inputs leave gaps in this table, and
/// checked graph forks can share the bodies that are present.
#[derive(Debug, Clone, Default)]
pub struct FunctionBodies(ArenaMap<flux_hir::Function, Arc<Body>>);

impl FunctionBodies {
    pub fn insert(&mut self, id: FunctionId, body: Body) -> Option<Body> {
        self.0.insert(id, Arc::new(body)).map(Arc::unwrap_or_clone)
    }

    pub fn remove(&mut self, id: FunctionId) -> Option<Body> {
        self.0.remove(id).map(Arc::unwrap_or_clone)
    }

    pub fn get(&self, id: FunctionId) -> Option<&Body> {
        self.0.get(id).map(Arc::as_ref)
    }

    pub fn get_mut(&mut self, id: FunctionId) -> Option<&mut Body> {
        self.0.get_mut(id).map(Arc::make_mut)
    }

    pub fn contains(&self, id: FunctionId) -> bool {
        self.0.contains(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (FunctionId, &Body)> {
        self.0.iter().map(|(id, body)| (id, body.as_ref()))
    }

    /// Whether `self` and `other` hold the same copy of `id`'s body.
    fn shares(&self, other: &Self, id: FunctionId) -> bool {
        (self.0.get(id).zip(other.0.get(id))).is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }

    fn append(&mut self, source: Self) {
        for (id, body) in source.0.into_entries() {
            self.0.insert(id, body);
        }
    }

    fn copy_into(&self, target: &mut Self) {
        for (id, body) in self.0.iter() {
            target.0.insert(id, body.clone());
        }
    }
}

impl std::ops::Index<FunctionId> for FunctionBodies {
    type Output = Body;

    fn index(&self, id: FunctionId) -> &Body {
        &self.0[id]
    }
}

#[test]
fn cloned_function_bodies_keep_mutations_private() {
    let first = FunctionId::from_raw(1);
    let last = FunctionId::from_raw(4096);
    let mut original = FunctionBodies::default();
    original.insert(first, Body::empty(Some(first)));
    original.insert(last, Body::empty(Some(last)));

    let mut fork = original.clone();
    assert!(std::ptr::eq(&original[first], &fork[first]));
    fork.get_mut(first)
        .unwrap()
        .c_strings
        .push(Box::from(&b"fork"[..]));
    assert!(original[first].c_strings.is_empty());
    assert_eq!(fork[first].c_strings[0].as_ref(), b"fork");
    assert!(std::ptr::eq(&original[last], &fork[last]));
    assert_eq!(
        fork.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        [first, last]
    );
}

/// The MIR of a file: one body per function with a body.
#[derive(Debug, Default)]
pub struct FileMir {
    /// Semantic build mode, including generated bodies that have no source calls.
    pub panic_strategy: PanicStrategy,
    pub bodies: FunctionBodies,
    /// Indexed templates from already built dependency objects.
    pub deferred_functions: flib::DeferredFunctions,
    /// Each closure's body, as the method of each `Fn`-family trait it
    /// implements: its own kind's, built from its expression and
    /// checked, and *shims* for the others, which call it (`call_once`
    /// of an `Fn` closure borrows it, calls `call`, then drops it). In
    /// terms of its owner's generic parameters.
    pub closures: rustc_hash::FxHashMap<(ClosureId, ClosureKind), Body>,
    /// Each constant's value, as MIR.
    pub consts: flux_arena::ArenaMap<flux_hir::Const, Body>,
    /// The values of the constants without generic parameters, and of
    /// the instances of others that code without any names.
    pub const_values: eval::ConstValues,
    /// The discriminants of the enums whose discriminants are not all
    /// literals, once evaluated.
    pub discriminants: Discriminants,
    pub diagnostics: Vec<flux_hir::Diagnostic>,
    pub warnings: Vec<flux_hir::Diagnostic>,
    /// [`Body::bugs`] of every body, also among `diagnostics`: code
    /// type checking should have ruled out, a bug in flux. Debug builds
    /// panic on them instead.
    pub bugs: Vec<flux_hir::Diagnostic>,
}

impl FileMir {
    /// Forks loaded import records before binding them to a source crate.
    /// Rows already validated during loading keep their IDs. Unread rows
    /// use the extended graph's own validation context and decoding budget.
    pub fn fork_imports(&self) -> Self {
        let mut budget = flux_hir::flib::AllocationBudget::forked_copies();
        let mut mir = self.copy_imports(self.deferred_functions.fork_imports(&mut budget));
        mir.const_values.deferred = self.const_values.deferred.fork_imports(&mut budget);
        mir
    }

    fn copy_imports(&self, deferred_functions: flib::DeferredFunctions) -> Self {
        Self {
            panic_strategy: self.panic_strategy,
            bodies: self.bodies.clone(),
            deferred_functions,
            closures: self.closures.clone(),
            consts: self.consts.clone(),
            const_values: self.const_values.clone(),
            discriminants: self.discriminants.clone(),
            ..Self::default()
        }
    }

    /// Templates borrowed from a separately compiled built-in suite.
    pub fn shared_builtin_mir(&self) -> Option<&FileMir> {
        Some(&self.deferred_functions.builtin_prefix.as_ref()?.suite)
    }

    /// The selected built-in templates when a compilation borrows a subset.
    pub fn restricted_builtin_functions(&self) -> Option<&rustc_hash::FxHashSet<FunctionId>> {
        self.deferred_functions
            .builtin_prefix
            .as_ref()?
            .reached
            .as_ref()
    }

    /// The borrowed suite's functions, if it decodes them on first use.
    pub(crate) fn shared_staged_functions(&self) -> Option<&flib::StagedFunctions> {
        self.deferred_functions.builtin_prefix.as_ref()?.staged()
    }

    /// Chooses the borrowed suite's bodies for code generation: with its
    /// small functions inlined, or as written for keel to optimize.
    pub fn inline_builtins(&mut self, inlined: bool) {
        if let Some(prefix) = &mut self.deferred_functions.builtin_prefix {
            prefix.inlined = inlined;
        }
    }

    /// The functions of a built-in suite that decodes them on first use.
    pub fn staged_functions(&self) -> Option<&flib::StagedFunctions> {
        self.deferred_functions.staged.as_deref()
    }

    pub fn has_function_body(&self, id: FunctionId) -> bool {
        self.bodies.contains(id)
            || self.deferred_functions.contains(id)
            || (self.deferred_functions.builtin_prefix.as_ref())
                .is_some_and(|prefix| prefix.provides(id))
    }

    pub fn function_body(
        &self,
        items: &flux_hir::ItemTree,
        sigs: &flux_ty::Signatures,
        id: FunctionId,
    ) -> Result<Option<&Body>, flux_hir::flib::Error> {
        if let Some(body) = self.bodies.get(id) {
            return Ok(Some(body));
        }
        if let Some(body) = self.shared_function_body(id)? {
            return Ok(Some(body));
        }
        self.deferred_functions.get(self, items, sigs, id)
    }

    /// [`Self::function_body`] as written, which constant evaluation runs
    /// even where code generation takes the functions with others inlined.
    pub(crate) fn written_function_body(
        &self,
        items: &flux_hir::ItemTree,
        sigs: &flux_ty::Signatures,
        id: FunctionId,
    ) -> Result<Option<&Body>, flux_hir::flib::Error> {
        if !self.bodies.contains(id)
            && let Some(prefix) = &self.deferred_functions.builtin_prefix
            && let Some(body) = prefix.written_body(id)?
        {
            return Ok(Some(body));
        }
        self.function_body(items, sigs, id)
    }

    fn shared_function_body(&self, id: FunctionId) -> Result<Option<&Body>, flux_hir::flib::Error> {
        match &self.deferred_functions.builtin_prefix {
            Some(prefix) => prefix.body(id),
            None => Ok(None),
        }
    }

    /// Whether this file itself has `id`'s body, rather than a dependency.
    pub(crate) fn has_own_body(&self, id: FunctionId) -> bool {
        self.bodies.contains(id)
            || self
                .staged_functions()
                .is_some_and(|staged| staged.contains(id))
    }

    pub(crate) fn own_body(&self, id: FunctionId) -> Result<Option<&Body>, flux_hir::flib::Error> {
        match (self.bodies.get(id), self.staged_functions()) {
            (None, Some(staged)) => staged.body(id),
            (body, _) => Ok(body),
        }
    }

    /// The number of decoded and indexed closure groups.
    pub fn deferred_closure_group_counts(&self) -> (usize, usize) {
        self.deferred_functions.closures.counts()
    }

    /// The number of decoded and indexed groups of data values.
    pub fn deferred_value_group_counts(&self) -> (usize, usize) {
        self.const_values.deferred.counts()
    }

    /// Keys of eager and indexed closure bodies in this crate's MIR table.
    pub fn closure_keys(&self) -> impl Iterator<Item = (ClosureId, ClosureKind)> + '_ {
        self.closures
            .keys()
            .copied()
            .chain(self.deferred_functions.closures.keys())
    }

    pub(crate) fn has_closure(&self, key: &(ClosureId, ClosureKind)) -> bool {
        self.closures.contains_key(key) || self.deferred_functions.closures.contains(key)
    }

    pub fn closure_body(&self, id: ClosureId, kind: ClosureKind) -> Option<&Body> {
        let key = (id, kind);
        self.closures
            .get(&key)
            .or_else(|| self.deferred_functions.closures.get(self, &key))
            .or_else(|| self.shared_builtin_mir()?.closures.get(&key))
    }

    pub fn deferred_error(&self) -> Option<&flux_hir::flib::Error> {
        self.deferred_functions
            .error()
            .or_else(|| self.deferred_functions.closures.error())
            .or_else(|| self.const_values.deferred.error())
            .or_else(|| self.shared_staged_functions()?.error())
    }

    /// Every body in a textual form like rustc's `-Zdump-mir`. Used by
    /// snapshot tests and `flux mir`.
    pub fn debug_dump(&self, hir: &flux_hir::Hir) -> String {
        pretty::file(self, hir)
    }

    /// The MIR of `instance`, and the generic arguments to substitute in
    /// it: a function's own, or for a `Fn`-family method on a closure,
    /// the closure's body or shim, with its owner's arguments.
    ///
    /// Decodes a dependency's body on first use. One that cannot be decoded
    /// is `None`, and [`Self::deferred_error`] then says why.
    pub fn instance_body(
        &self,
        items: &flux_hir::ItemTree,
        sigs: &flux_ty::Signatures,
        instance: flux_ty::Instance,
    ) -> Option<(&Body, GenericArgs)> {
        match self.function_body(items, sigs, instance.function).ok()? {
            Some(body) => Some((body, instance.args)),
            None => self.closure_instance_body(items, instance),
        }
    }

    fn closure_instance_body(
        &self,
        items: &flux_hir::ItemTree,
        instance: flux_ty::Instance,
    ) -> Option<(&Body, GenericArgs)> {
        let (id, args) = match instance.args.first()?.kind() {
            TyKind::Closure(id, args) => (id, args),
            _ => return None,
        };
        let mode = fn_method_kind(items, instance.function)?;
        let body = self.closure_body(id, mode)?;
        Some((body, flux_ty::ClosureArgs::split(args).parent))
    }

    pub fn has_instance_body(
        &self,
        items: &flux_hir::ItemTree,
        instance: flux_ty::Instance,
    ) -> bool {
        self.has_function_body(instance.function)
            || self.closure_instance_body(items, instance).is_some()
    }
}

/// The `Fn`-family trait `function` is the method of, if it is `call`,
/// `call_mut` or `call_once`.
pub fn fn_method_kind(items: &flux_hir::ItemTree, function: FunctionId) -> Option<ClosureKind> {
    match items.functions[function].owner? {
        flux_hir::Owner::Trait(t) => flux_ty::fn_trait_kind(items, t),
        flux_hir::Owner::Impl(_) => None,
    }
}

impl Body {
    /// The functions the body calls, or names as values: function items
    /// (`.all(u8::is_ascii_digit)`), in its locals' types and its calls'
    /// generic arguments, which a shim may call once monomorphized, and
    /// functions coerced to pointers.
    pub fn callees(&self) -> smallvec::SmallVec<[FunctionId; 4]> {
        let mut found = smallvec::SmallVec::new();
        for body in &self.inline_constants {
            found.extend(body.callees());
        }
        let mut short_seen = smallvec::SmallVec::<[Ty; 16]>::new();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut stack: smallvec::SmallVec<[Ty; 16]> = self.locals.values().map(|l| l.ty).collect();
        for data in self.blocks.values() {
            if let TerminatorKind::Call {
                func, generic_args, ..
            } = &data.terminator.kind
            {
                found.push(*func);
                stack.extend(generic_args.iter().copied());
            }
            let mut operand = |op: &Operand| match op {
                Operand::Const(Constant::Fn { function, args, .. }) => {
                    found.push(*function);
                    stack.extend(args.iter().copied());
                }
                Operand::Const(Constant::FnItem(ty)) => stack.push(*ty),
                _ => {}
            };
            for statement in &data.statements {
                if let StatementKind::Assign(_, rvalue) = &statement.kind {
                    rvalue.operands().for_each(&mut operand);
                }
            }
            data.terminator.kind.operands().for_each(&mut operand);
        }
        while let Some(ty) = stack.pop() {
            // Leaves other than function items cannot name callees. Most
            // locals have primitive types, so they need no visited-set entry.
            let kind = ty.kind();
            if !matches!(kind, TyKind::FnDef(_)) && ty.children().next().is_none() {
                continue;
            }
            if short_seen.len() < 16 {
                if short_seen.contains(&ty) {
                    continue;
                }
                short_seen.push(ty);
            } else {
                if seen.is_empty() {
                    seen.extend(short_seen.iter().copied());
                }
                if !seen.insert(ty) {
                    continue;
                }
            }
            if let TyKind::FnDef(def) = kind {
                found.push(def.function);
            }
            stack.extend(ty.children());
        }
        found
    }

    /// The methods the body's trait objects' vtables may hold: those of
    /// the traits (and supertraits) of what it unsizes values to.
    pub fn object_methods(&self, items: &flux_hir::ItemTree) -> Vec<FunctionId> {
        let mut traits = Vec::new();
        for data in self.blocks.values() {
            for statement in &data.statements {
                if let StatementKind::Assign(_, Rvalue::Unsize(_, to)) = &statement.kind
                    && let Some(trait_) = flux_ty::objects::unsize_trait(items, *to)
                    && !traits.contains(&trait_)
                {
                    traits.push(trait_);
                }
            }
        }
        // And what drops a value in place, which a vtable's first word
        // calls.
        let drop = (!traits.is_empty())
            .then(|| flux_ty::objects::drop_in_place(items))
            .flatten();
        traits
            .into_iter()
            .flat_map(|t| flux_solve::objects::supertraits_of(items, t))
            .flat_map(|t| items.traits[t].functions.iter().copied())
            .chain(drop)
            .chain(
                self.inline_constants
                    .iter()
                    .flat_map(|body| body.object_methods(items)),
            )
            .collect()
    }

    /// The constant items the body uses, with their generic arguments.
    pub fn const_items(&self) -> Vec<flux_ty::ConstInstance> {
        let mut found: Vec<_> = self
            .inline_constants
            .iter()
            .flat_map(Body::const_items)
            .collect();
        let mut operand = |op: &Operand| {
            if let Operand::Const(
                Constant::Item { id, args, .. } | Constant::ItemRef { id, args, .. },
            ) = op
            {
                found.push(flux_ty::ConstInstance { konst: *id, args });
            } else if let Operand::Const(Constant::Static { id, .. }) = op {
                found.push(flux_ty::ConstInstance {
                    konst: *id,
                    args: &[],
                });
            }
        };
        for data in self.blocks.values() {
            for statement in &data.statements {
                if let StatementKind::Assign(_, rvalue) = &statement.kind {
                    rvalue.operands().for_each(&mut operand);
                }
            }
            data.terminator.kind.operands().for_each(&mut operand);
        }
        found
    }
}

impl Rvalue {
    /// The operands it reads.
    pub fn operands(&self) -> impl Iterator<Item = &Operand> {
        let (fixed, rest): ([Option<&Operand>; 3], &[Operand]) = match self {
            Self::Use(op)
            | Self::UnaryOp(_, op)
            | Self::Cast(op, _)
            | Self::Repeat(op, _)
            | Self::Unsize(op, _) => ([Some(op), None, None], &[]),
            Self::WithAddr(l, r) | Self::BinaryOp(_, l, r) => ([Some(l), Some(r), None], &[]),
            Self::Subslice { slice, start, end } => ([Some(slice), Some(start), Some(end)], &[]),
            Self::Aggregate(_, ops) | Self::InlineAsm { inputs: ops, .. } => ([None; 3], ops),
            Self::OffsetOf(..)
            | Self::Ref { .. }
            | Self::Discriminant(_)
            | Self::DiscriminantForDrop(_)
            | Self::Len { .. } => ([None; 3], &[]),
        };
        fixed.into_iter().flatten().chain(rest)
    }
}

impl TerminatorKind {
    /// The operands it reads, in evaluation order.
    pub fn operands(&self) -> impl Iterator<Item = &Operand> {
        let (first, rest): (Option<&Operand>, &[Operand]) = match self {
            Self::SwitchInt { discr, .. } => (Some(discr), &[]),
            Self::Call { args, .. } => (None, args),
            Self::CallIndirect { callee, args, .. } => (Some(callee), args),
            Self::Assert { cond, .. } => (Some(cond), &[]),
            Self::Goto(_)
            | Self::Drop { .. }
            | Self::Return
            | Self::UnwindResume
            | Self::UnwindTerminate
            | Self::Unreachable => (None, &[]),
        };
        first.into_iter().chain(rest)
    }
}

#[cfg(test)]
mod unwind_tests;
