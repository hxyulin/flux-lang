//! Types, interned.
//!
//! A [`Ty`] is a 4-byte handle into one process-wide table of [`TyKind`]s,
//! so types compare and hash as integers, and a type that contains types
//! (`*const T`, `(A, B)`) stays `Copy`. The primitive types are interned
//! first, so [`Ty::BOOL`] and [`Ty::int`] are constants. Lists of types (a
//! tuple's elements, a struct's generic arguments) are interned too, and
//! live for the rest of the process, like the table.
//!
//! A generic item's types mention its parameters ([`TyKind::Param`]);
//! [`Ty::subst`] replaces them with the arguments of one use of it.
//!
//! Reading a type's kind takes no lock: kinds live in an append-only
//! table of write-once slots, as the symbol interner's strings do, since
//! type checking reads them constantly. Interning looks in a per-thread
//! cache first and then in one of many shards, each with its own lock, so
//! threads checking bodies in parallel rarely wait for each other.

use std::cell::Cell;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock, RwLock};

use hashbrown::HashTable;
use rustc_hash::{FxBuildHasher, FxHashMap};

use flux_arena::StaticSliceArena;

use flux_hir::{ConstId, FunctionId, StructId, TraitId};
use flux_intern::{Symbol, sym};

/// A type: a handle to its [`TyKind`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ty(u32);

/// What a type is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TyKind {
    Int(IntTy),
    Float(FloatTy),
    Bool,
    /// `char`: a Unicode scalar value, held as a `u32`.
    Char,
    /// `str`: UTF-8 text, unsized like a slice of bytes, so only behind
    /// a pointer.
    Str,
    /// `(A, B)`; `()` is the empty tuple, [`Ty::UNIT`].
    Tuple(&'static [Ty]),
    /// A struct, with its generic arguments.
    Adt(AdtId, GenericArgs),
    /// A generic parameter of the item whose types these are.
    Param(ParamTy),
    /// `<T as Tr>::Out`: a trait's associated type for a type, where it
    /// cannot be replaced by what it is (yet).
    Alias(AliasTy),
    /// The `impl Trait` of a function's return type: a type of its own,
    /// known only by its bounds, but for code generation, which reveals
    /// the type the function's body returns.
    Opaque(OpaqueTy),
    /// `!`
    Never,
    /// `*const T` and `*mut T`.
    RawPtr(Mutability, Ty),
    /// `&T` and `&mut T`.
    Ref(Mutability, Ty),
    /// `[T; N]`: its element type and its length, a constant of type
    /// `usize` ([`TyKind::Value`], a const parameter, or a variable).
    Array(Ty, Ty),
    /// `[T]`: unsized, so only behind a pointer.
    Slice(Ty),
    /// `core::ffi::CStr`: a NUL-terminated string, only behind a reference.
    CStr,
    /// `dyn Tr<A, Out = B>`: a trait object, unsized, so only behind a
    /// pointer, whose type is known at run time. Its lifetime bound is
    /// a region slot, as lifetimes are.
    Dynamic(DynTy),
    /// The type of a function item, `fn(i32) -> i32 {double}`: one per
    /// function and generic arguments, with no value to hold, which
    /// coerces to a function pointer of its signature.
    FnDef(FnDefTy),
    /// A function pointer, `fn(i32) -> i32`.
    FnPtr(FnSigTy),
    /// The type of a closure expression: unique to it, with its owner's
    /// generic arguments followed by [`ClosureArgs`]' three.
    Closure(ClosureId, GenericArgs),
    /// An inference variable; never present after inference.
    Infer(InferVar),
    /// A constant as a generic argument or array length (`3` in `[T;
    /// 3]` and `Stack<i32, 3>`): not a type, but held as one, so that
    /// generic arguments, substitution and inference treat types and
    /// constants alike, as const parameters are generic parameters
    /// ([`TyKind::Param`]) and inferred ones variables.
    Value(ConstVal),
    /// The type of an erroneous expression, already reported. It unifies
    /// with everything, so one error does not cause others.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mutability {
    Not,
    Mut,
}

/// An integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

/// IEEE binary32 and binary64.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}
impl FloatTy {
    pub fn bits(self) -> u32 {
        match self {
            Self::F32 => 32,
            Self::F64 => 64,
        }
    }
    pub fn name(self) -> Symbol {
        match self {
            Self::F32 => sym::f32,
            Self::F64 => sym::f64,
        }
    }
    pub fn from_name(name: Symbol) -> Option<Self> {
        match name.as_str() {
            "f32" => Some(Self::F32),
            "f64" => Some(Self::F64),
            _ => None,
        }
    }
}

/// The value of a constant of type `ty` (an integer type, `bool` or
/// `char`), as bits, an integer's truncated to its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConstVal {
    pub ty: Ty,
    lo: u64,
    hi: u64,
}

impl ConstVal {
    pub fn new(ty: Ty, bits: u128) -> ConstVal {
        ConstVal {
            ty,
            lo: bits as u64,
            hi: (bits >> 64) as u64,
        }
    }

    pub fn bits(self) -> u128 {
        (u128::from(self.hi) << 64) | u128::from(self.lo)
    }
}

impl fmt::Display for ConstVal {
    /// As rustc writes const arguments: `3`, `-1`, `true`, `'a'`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bits = self.bits();
        match self.ty.kind() {
            TyKind::Bool => write!(f, "{}", bits != 0),
            TyKind::Char => match char::from_u32(bits as u32) {
                Some(c) => write!(f, "{c:?}"),
                None => write!(f, "{bits}"),
            },
            TyKind::Int(int) if int.is_signed() => {
                let shift = 128 - int.bits();
                write!(f, "{}", ((bits as i128) << shift) >> shift)
            }
            _ => write!(f, "{bits}"),
        }
    }
}

/// A struct, and its name for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdtId {
    pub strukt: StructId,
    pub name: Symbol,
}

/// `<T as Tr<A>>::Out`: associated type `name` of trait `trait_`, with
/// `args` its `Self` then the trait's own arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AliasTy {
    pub trait_: TraitId,
    pub trait_name: Symbol,
    pub name: Symbol,
    pub args: GenericArgs,
    /// Declaration arities only; actual lifetime values belong to occurrence rows.
    pub owner_lifetimes: u32,
    pub family_lifetimes: u32,
    /// The family's own type/const arguments, separate from trait membership.
    pub family_args: GenericArgs,
}

impl AliasTy {
    pub fn map_args(self, mut f: impl FnMut(Ty) -> Ty) -> Self {
        Self {
            args: map_interned_list(self.args, &mut f),
            family_args: map_interned_list(self.family_args, f),
            ..self
        }
    }

    fn try_map_args(self, mut f: impl FnMut(Ty) -> Option<Ty>) -> Option<Self> {
        let args = try_map_interned_list(self.args, &mut f)?;
        let family_args = try_map_interned_list(self.family_args, f)?;
        Some(Self {
            args,
            family_args,
            ..self
        })
    }

    pub fn template_args(self) -> Vec<Ty> {
        self.args.iter().chain(self.family_args).copied().collect()
    }

    pub fn self_ty(self) -> Ty {
        self.args[0]
    }
}

/// The `impl Trait` with index `index` in `function`'s return type, with
/// generic arguments for all of the function's parameters (its owner's
/// first), which it captures, as edition 2024 does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OpaqueTy {
    pub function: FunctionId,
    pub index: u32,
    /// As written, which is how rustc names it: `impl Iterator<Item = u32>`.
    pub name: Symbol,
    pub args: GenericArgs,
    /// How many lifetimes it captures: its region slots, before its
    /// arguments'.
    pub lifetimes: u32,
}

/// `dyn Tr<A, Out = B>`: its trait, the trait's generic arguments after
/// `Self`, and the associated types of the trait and its supertraits,
/// each named and given, in the order `flux_solve::objects::dyn_assoc`
/// gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DynTy {
    /// Represented callable inputs, including bound and captured regions.
    pub callable: Option<Ty>,
    /// Quantified non-callable principal and equality rows. The function
    /// signature is a region schema only and has no runtime callable meaning.
    pub quantified: Option<Ty>,
    /// Canonically ordered, trusted auto-trait bounds of this object.
    pub auto_traits: &'static [crate::TraitRef],
    pub trait_: TraitId,
    pub name: Symbol,
    pub args: GenericArgs,
    /// The owning trait of each associated type in `assoc_names`/`assoc_tys`.
    pub assoc_traits: &'static [TraitId],
    /// The associated types' names, as `assoc_tys` gives them.
    pub assoc_names: &'static [Symbol],
    pub assoc_tys: GenericArgs,
}

impl DynTy {
    pub fn quantified_signature(self) -> Option<FnSigTy> {
        match self.quantified?.kind() {
            TyKind::FnPtr(signature) => Some(signature),
            _ => None,
        }
    }
    /// Validate the parameter layout used by a quantified ordinary object.
    pub fn valid_quantified(self, owners: usize) -> bool {
        let Some(signature) = self.quantified_signature() else {
            return self.quantified.is_none();
        };
        let Some(recipe) = signature.regions else {
            return false;
        };
        let Some(principal) = signature.params().get(..owners) else {
            return false;
        };
        self.callable.is_none()
            && !signature.is_unsafe
            && signature.abi == flux_hir::Abi::Rust
            && signature.ret() == Ty::UNIT
            && signature.params().len() == owners + self.args.len() + self.assoc_tys.len()
            && principal.iter().all(
                |ty| matches!(ty.kind(), TyKind::Ref(Mutability::Not, inner) if inner == Ty::UNIT),
            )
            && signature.params()[owners..].iter().copied().eq(self
                .args
                .iter()
                .chain(self.assoc_tys)
                .copied())
            && recipe.inputs_output.len() == signature.params().len() + 1
            && recipe.projections.is_empty()
            && recipe.inputs_output[..owners]
                .iter()
                .all(|row| matches!(&**row, [FnRegion::Bound(index)] if *index < recipe.bound))
            && (0..recipe.bound).all(|index| {
                recipe.inputs_output[..owners]
                    .iter()
                    .any(|row| **row == [FnRegion::Bound(index)])
            })
            && recipe
                .inputs_output
                .last()
                .is_some_and(|row| row.is_empty())
    }
    pub fn callable_signature(self) -> Option<FnSigTy> {
        match self.callable?.kind() {
            TyKind::FnPtr(signature) => Some(signature),
            _ => None,
        }
    }
    /// The type its associated type `name` is, if it has one so named.
    pub fn assoc(self, name: Symbol) -> Option<Ty> {
        let i = self.assoc_names.iter().position(|&n| n == name)?;
        self.assoc_tys.get(i).copied()
    }

    /// The type associated type `name` of owning trait `trait_` is, if present.
    pub fn assoc_for(self, trait_: TraitId, name: Symbol) -> Option<Ty> {
        let i = self
            .assoc_traits
            .iter()
            .zip(self.assoc_names)
            .position(|(&owner, &n)| owner == trait_ && n == name)?;
        self.assoc_tys.get(i).copied()
    }

    /// The same with each type in it replaced by `f`'s.
    pub fn map(self, mut f: impl FnMut(Ty) -> Ty) -> DynTy {
        let args = map_interned_list(self.args, &mut f);
        let assoc = map_interned_list(self.assoc_tys, &mut f);
        let callable = self.callable.map(&mut f);
        let quantified = self.quantified.map(&mut f);
        DynTy {
            callable,
            quantified,
            args,
            assoc_tys: assoc,
            ..self
        }
    }

    fn try_map(self, mut f: impl FnMut(Ty) -> Option<Ty>) -> Option<DynTy> {
        let args = try_map_interned_list(self.args, &mut f)?;
        let assoc = try_map_interned_list(self.assoc_tys, &mut f)?;
        let callable = match self.callable {
            Some(t) => Some(f(t)?),
            None => None,
        };
        let quantified = match self.quantified {
            Some(t) => Some(f(t)?),
            None => None,
        };
        Some(DynTy {
            callable,
            quantified,
            args,
            assoc_tys: assoc,
            ..self
        })
    }
}

/// `traits`, interned, for [`DynTy::assoc_traits`].
pub fn trait_id_list(traits: &[TraitId]) -> &'static [TraitId] {
    use std::sync::Mutex;
    type TraitLists = (
        HashTable<(u64, &'static [TraitId])>,
        StaticSliceArena<TraitId>,
    );
    static LISTS: LazyLock<Mutex<TraitLists>> =
        LazyLock::new(|| Mutex::new((HashTable::new(), StaticSliceArena::default())));
    if traits.is_empty() {
        return &[];
    }
    let hash = FxBuildHasher.hash_one(traits);
    let mut lists = LISTS.lock().unwrap();
    if let Some(&(_, list)) = lists.0.find(hash, |&(h, list)| h == hash && list == traits) {
        return list;
    }
    let list = lists.1.alloc(traits);
    lists.0.insert_unique(hash, (hash, list), |&(h, _)| h);
    list
}

/// `names`, interned, for [`DynTy::assoc_names`].
pub fn symbol_list(names: &[Symbol]) -> &'static [Symbol] {
    use std::sync::Mutex;
    type SymbolLists = (
        HashTable<(u64, &'static [Symbol])>,
        StaticSliceArena<Symbol>,
    );
    static LISTS: LazyLock<Mutex<SymbolLists>> =
        LazyLock::new(|| Mutex::new((HashTable::new(), StaticSliceArena::default())));
    if names.is_empty() {
        return &[];
    }
    let hash = FxBuildHasher.hash_one(names);
    let mut lists = LISTS.lock().unwrap();
    if let Some(&(_, list)) = lists.0.find(hash, |&(h, list)| h == hash && list == names) {
        return list;
    }
    let list = lists.1.alloc(names);
    lists.0.insert_unique(hash, (hash, list), |&(h, _)| h);
    list
}

/// Intern the canonical extra auto-trait bounds of a dynamic type.
pub fn object_auto_traits(bounds: &[crate::TraitRef]) -> &'static [crate::TraitRef] {
    use std::sync::Mutex;
    type Lists = (
        HashTable<(u64, &'static [crate::TraitRef])>,
        StaticSliceArena<crate::TraitRef>,
    );
    static LISTS: LazyLock<Mutex<Lists>> =
        LazyLock::new(|| Mutex::new((HashTable::new(), StaticSliceArena::default())));
    if bounds.is_empty() {
        return &[];
    }
    let hash = FxBuildHasher.hash_one(bounds);
    let mut lists = LISTS.lock().unwrap();
    if let Some(&(_, list)) = lists.0.find(hash, |&(h, list)| h == hash && list == bounds) {
        return list;
    }
    let list = lists.1.alloc(bounds);
    lists.0.insert_unique(hash, (hash, list), |&(h, _)| h);
    list
}

/// One instruction in a function pointer's lifetime recipe. The indices
/// are relative to that pointer's binder, free-region slots, and captured
/// types. No item-tree identity or source lifetime name survives here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FnRegion {
    Bound(u32),
    Free(u32),
    Static,
    /// Splice the region slots of this captured type after substitution.
    Type(u32),
    /// Materialize a bound-dependent associated output from its input recipe.
    Projection(u32),
}

/// One associated output's template and original occurrence input recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FnProjection {
    pub alias: AliasTy,
    pub inputs: &'static [FnRegion],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FnPtrRegions {
    pub bound: u32,
    pub free: u32,
    /// One recipe per parameter, then the result.
    pub inputs_output: &'static [&'static [FnRegion]],
    pub types: &'static [Ty],
    pub projections: &'static [FnProjection],
}

impl FnPtrRegions {
    pub fn intern(bound: u32, free: u32, rows: &[Vec<FnRegion>], types: &[Ty]) -> &'static Self {
        Self::intern_with_projections(bound, free, rows, types, &[])
    }

    pub fn intern_with_projections(
        bound: u32,
        free: u32,
        rows: &[Vec<FnRegion>],
        types: &[Ty],
        projections: &[(AliasTy, Vec<FnRegion>)],
    ) -> &'static Self {
        use std::sync::Mutex;
        type Regions = (
            HashTable<(u64, &'static FnPtrRegions)>,
            StaticSliceArena<FnRegion>,
            StaticSliceArena<&'static [FnRegion]>,
            StaticSliceArena<FnPtrRegions>,
            StaticSliceArena<FnProjection>,
        );
        static REGIONS: LazyLock<Mutex<Regions>> = LazyLock::new(|| {
            Mutex::new((
                HashTable::new(),
                StaticSliceArena::default(),
                StaticSliceArena::default(),
                StaticSliceArena::default(),
                StaticSliceArena::default(),
            ))
        });
        let hash = FxBuildHasher.hash_one((bound, free, rows, types, projections));
        let mut arena = REGIONS.lock().unwrap();
        if let Some(&(_, found)) = arena.0.find(hash, |&(h, r)| {
            h == hash
                && r.bound == bound
                && r.free == free
                && r.projections.len() == projections.len()
                && r.projections
                    .iter()
                    .zip(projections)
                    .all(|(stored, (alias, inputs))| {
                        stored.alias == *alias && stored.inputs == inputs.as_slice()
                    })
                && r.types == types
                && r.inputs_output.len() == rows.len()
                && r.inputs_output
                    .iter()
                    .zip(rows)
                    .all(|(a, b)| *a == b.as_slice())
        }) {
            return found;
        }
        let rows: Vec<_> = rows.iter().map(|row| arena.1.alloc(row)).collect();
        let rows = arena.2.alloc(&rows);
        let projections: Vec<_> = projections
            .iter()
            .map(|(alias, inputs)| FnProjection {
                alias: *alias,
                inputs: arena.1.alloc(inputs),
            })
            .collect();
        let projections = arena.4.alloc(&projections);
        let value = FnPtrRegions {
            bound,
            free,
            inputs_output: rows,
            types: Ty::list(types),
            projections,
        };
        let value = &arena.3.alloc(&[value])[0];
        arena.0.insert_unique(hash, (hash, value), |&(h, _)| h);
        value
    }
}

/// A function's signature as a type: its parameters' types then its
/// return type, and whether calling it is `unsafe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FnSigTy {
    /// Present on pointer types, rather than a function item's signature.
    pub regions: Option<&'static FnPtrRegions>,
    pub inputs_output: &'static [Ty],
    pub is_unsafe: bool,
    pub is_variadic: bool,
    pub abi: flux_hir::Abi,
}

impl FnSigTy {
    pub fn new(params: &[Ty], ret: Ty, is_unsafe: bool) -> FnSigTy {
        let all = intern_types(params.iter().copied().chain([ret]));
        FnSigTy {
            regions: None,
            inputs_output: all,
            is_unsafe,
            is_variadic: false,
            abi: flux_hir::Abi::Rust,
        }
    }

    pub fn params(self) -> &'static [Ty] {
        &self.inputs_output[..self.inputs_output.len() - 1]
    }

    pub fn ret(self) -> Ty {
        self.inputs_output[self.inputs_output.len() - 1]
    }

    /// The signature with each type replaced by `f`'s.
    pub fn map(self, mut f: impl FnMut(Ty) -> Ty) -> FnSigTy {
        let list = map_interned_list(self.inputs_output, &mut f);
        let regions = self.regions.map(|r| {
            let types = map_interned_list(r.types, &mut f);
            let mut proj_changed = false;
            let mapped_aliases: Vec<_> = if r.projections.is_empty() {
                Vec::new()
            } else {
                r.projections
                    .iter()
                    .map(|p| {
                        let alias = p.alias.map_args(&mut f);
                        if alias != p.alias {
                            proj_changed = true;
                        }
                        alias
                    })
                    .collect()
            };
            if std::ptr::eq(types, r.types) && !proj_changed {
                r
            } else {
                let projections: Vec<_> = mapped_aliases
                    .into_iter()
                    .zip(r.projections)
                    .map(|(alias, p)| (alias, p.inputs.to_vec()))
                    .collect();
                let rows: Vec<_> = r.inputs_output.iter().map(|row| row.to_vec()).collect();
                FnPtrRegions::intern_with_projections(r.bound, r.free, &rows, types, &projections)
            }
        });
        FnSigTy {
            regions,
            inputs_output: list,
            ..self
        }
    }

    fn try_map(self, mut f: impl FnMut(Ty) -> Option<Ty>) -> Option<FnSigTy> {
        let list = try_map_interned_list(self.inputs_output, &mut f)?;
        let regions = match self.regions {
            None => None,
            Some(r) => {
                let types = try_map_interned_list(r.types, &mut f)?;
                let mut proj_changed = false;
                let mut mapped_aliases = Vec::new();
                if !r.projections.is_empty() {
                    mapped_aliases.reserve(r.projections.len());
                    for p in r.projections {
                        let alias = p.alias.try_map_args(&mut f)?;
                        if alias != p.alias {
                            proj_changed = true;
                        }
                        mapped_aliases.push(alias);
                    }
                }
                if std::ptr::eq(types, r.types) && !proj_changed {
                    Some(r)
                } else {
                    let projections: Vec<_> = mapped_aliases
                        .into_iter()
                        .zip(r.projections)
                        .map(|(alias, p)| (alias, p.inputs.to_vec()))
                        .collect();
                    let rows: Vec<_> = r.inputs_output.iter().map(|row| row.to_vec()).collect();
                    Some(FnPtrRegions::intern_with_projections(
                        r.bound,
                        r.free,
                        &rows,
                        types,
                        &projections,
                    ))
                }
            }
        };
        Some(FnSigTy {
            regions,
            inputs_output: list,
            ..self
        })
    }
}

/// The item body containing a closure expression. Statics share constant bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClosureOwner {
    Function(FunctionId),
    Const(ConstId),
}

/// A closure: its enclosing item body and its position among the closures
/// there (`Body::closures`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClosureId {
    pub owner: ClosureOwner,
    pub index: u32,
}

/// Which of the `Fn`-family traits a closure implements: all three for
/// `Fn`, `FnMut` and `FnOnce` for `FnMut`, `FnOnce` alone for `FnOnce`.
/// As in rustc, a closure's type holds it as a type, `i8`, `i16` or
/// `i32`, so that it can be inferred like its other parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClosureKind {
    Fn,
    FnMut,
    FnOnce,
}

impl ClosureKind {
    pub fn as_ty(self) -> Ty {
        Ty::int(match self {
            ClosureKind::Fn => IntTy::I8,
            ClosureKind::FnMut => IntTy::I16,
            ClosureKind::FnOnce => IntTy::I32,
        })
    }

    pub fn from_ty(ty: Ty) -> Option<ClosureKind> {
        match ty.kind() {
            TyKind::Int(IntTy::I8) => Some(ClosureKind::Fn),
            TyKind::Int(IntTy::I16) => Some(ClosureKind::FnMut),
            TyKind::Int(IntTy::I32) => Some(ClosureKind::FnOnce),
            _ => None,
        }
    }

    /// The trait's name.
    pub fn name(self) -> &'static str {
        match self {
            ClosureKind::Fn => "Fn",
            ClosureKind::FnMut => "FnMut",
            ClosureKind::FnOnce => "FnOnce",
        }
    }
}

/// A function item's type: the function, its name for messages, its
/// generic arguments, and its signature with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FnDefTy {
    pub function: FunctionId,
    pub name: Symbol,
    pub args: GenericArgs,
    /// Region slots belonging to this item's enclosing impl or trait.
    pub owner_lifetimes: u32,
    /// Early-bound lifetimes of the function itself, fixed by the item value.
    pub early_lifetimes: u32,
    pub sig: FnSigTy,
}

impl FnDefTy {
    pub fn fixed_region_count(self) -> usize {
        self.owner_lifetimes as usize + self.early_lifetimes as usize
    }
}

/// The last three generic arguments of a closure's type: its kind
/// ([`ClosureKind::as_ty`]), its signature as the tuple `(params, ret)`
/// with `params` a tuple, and the tuple of the types of what it captures
/// (its fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosureArgs {
    pub parent: GenericArgs,
    pub kind: Ty,
    pub sig: Ty,
    pub upvars: Ty,
}

impl ClosureArgs {
    pub fn split(args: GenericArgs) -> ClosureArgs {
        let n = args.len();
        assert!(n >= 3, "a closure's type has its three parts");
        ClosureArgs {
            parent: &args[..n - 3],
            kind: args[n - 3],
            sig: args[n - 2],
            upvars: args[n - 1],
        }
    }

    /// The tuple of the parameters' types.
    pub fn params(&self) -> Ty {
        match self.sig.kind() {
            TyKind::Tuple([params, _]) => *params,
            _ => Ty::ERROR,
        }
    }

    pub fn ret(&self) -> Ty {
        match self.sig.kind() {
            TyKind::Tuple([_, ret]) => *ret,
            _ => Ty::ERROR,
        }
    }

    /// The captured values' types, once known.
    pub fn upvar_types(&self) -> &'static [Ty] {
        match self.upvars.kind() {
            TyKind::Tuple(list) => list,
            _ => &[],
        }
    }

    pub fn closure_kind(&self) -> Option<ClosureKind> {
        ClosureKind::from_ty(self.kind)
    }
}

/// The generic arguments of a use of a generic item: one type per
/// parameter, in order, the `impl` block's first for an associated item.
pub type GenericArgs = &'static [Ty];

/// A generic parameter: the `index`th of its item's, counting the `impl`
/// block's first, as in [`GenericArgs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParamTy {
    pub index: u32,
    pub name: Symbol,
}

/// A type variable of one body's inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InferVar(pub u32);

impl InferVar {
    /// `_` written in a type in a body, before inference gives it a
    /// variable of its own.
    pub const PLACEHOLDER: InferVar = InferVar(u32::MAX);
}

/// The interning side: what each kind's and list's index is, split into
/// shards by hash, each on its own cache line, so threads interning
/// different types seldom touch the same lock (as the symbol interner's
/// shards are). Indices come from one counter, so they stay dense.
struct Interner {
    kinds: [Shard<u32>; SHARDS],
    lists: [CachePadded<RwLock<ListShard>>; SHARDS],
    next: AtomicU32,
}

/// `(hash, value)`; the hash is kept to make resizing cheap. Readers share
/// the lock; inserting takes it exclusively.
type Shard<T> = CachePadded<RwLock<HashTable<(u64, T)>>>;

const SHARDS: usize = 64;

/// Keeps each shard's lock on its own cache line (128 bytes on Apple
/// silicon), so threads locking neighboring shards do not slow each other.
#[repr(align(128))]
struct CachePadded<T>(T);

/// Entries in each thread's caches of interned kinds and lists: 4096 × 16
/// and 4096 × 24 bytes, 160 KiB per thread.
const CACHE_SLOTS: usize = 4096;

/// How many nodes with parameters a type may have to be substituted
/// without a table of the nodes done.
const SUBSTITUTION_NODES: u32 = 64;

// Borrow checking repeatedly substitutes the same small generic argument lists.
// Keep arguments inline and bound the storage independently of the input size.
const SUBSTITUTION_ARGS: usize = 4;

#[derive(Clone, Copy)]
struct Substitution {
    argument_count: u8,
    arguments: [Ty; SUBSTITUTION_ARGS],
    input: Ty,
    output: Ty,
}

thread_local! {
    static CACHE_SUBSTITUTIONS: Cell<bool> = const { Cell::new(false) };
    static SUBSTITUTIONS: [Cell<Option<Substitution>>; CACHE_SLOTS] =
        const { [const { Cell::new(None) }; CACHE_SLOTS] };
}

/// Marks an empty cache slot; never a real type.
const EMPTY: Ty = Ty(u32::MAX);

thread_local! {
    /// A direct-mapped cache of recently interned kinds, `(hash, type)`:
    /// most kinds a body interns it has interned before, and looking them
    /// up here takes no lock at all.
    static CACHE: [Cell<(u64, Ty)>; CACHE_SLOTS] =
        const { [const { Cell::new((0, EMPTY)) }; CACHE_SLOTS] };
    /// The same for lists, `(hash, list)`; an empty slot holds the empty
    /// list, which is never interned.
    static LIST_CACHE: [Cell<(u64, &'static [Ty])>; CACHE_SLOTS] =
        const { [const { Cell::new((0, &[])) }; CACHE_SLOTS] };
}

/// The shard of a value whose hash is `hash`. hashbrown uses the low bits
/// of the hash for the bucket and the top seven for its tag, so take the
/// shard from the middle.
fn shard(hash: u64) -> usize {
    (hash >> 40) as usize % SHARDS
}

/// Keep the common cases inline. Rare, large variants such as trait
/// objects would otherwise determine the size of every interned type.
/// Projections are common enough to store just their payload out of line.
#[derive(Debug)]
enum StoredKind {
    Adt(AdtId, GenericArgs),
    Tuple(&'static [Ty]),
    Ref(Mutability, Ty),
    Array(Ty, Ty),
    Closure(ClosureId, GenericArgs),
    Infer(InferVar),
    Alias(Box<AliasTy>),
    Other(Box<TyKind>),
}

impl StoredKind {
    fn new(kind: TyKind) -> Self {
        match kind {
            TyKind::Adt(id, args) => Self::Adt(id, args),
            TyKind::Tuple(fields) => Self::Tuple(fields),
            TyKind::Ref(mutability, ty) => Self::Ref(mutability, ty),
            TyKind::Array(ty, len) => Self::Array(ty, len),
            TyKind::Closure(id, args) => Self::Closure(id, args),
            TyKind::Infer(var) => Self::Infer(var),
            TyKind::Alias(alias) => Self::Alias(Box::new(alias)),
            other => Self::Other(Box::new(other)),
        }
    }

    #[inline]
    fn kind(&self) -> TyKind {
        match *self {
            Self::Adt(id, args) => TyKind::Adt(id, args),
            Self::Tuple(fields) => TyKind::Tuple(fields),
            Self::Ref(mutability, ty) => TyKind::Ref(mutability, ty),
            Self::Array(ty, len) => TyKind::Array(ty, len),
            Self::Closure(id, args) => TyKind::Closure(id, args),
            Self::Infer(var) => TyKind::Infer(var),
            Self::Alias(ref alias) => TyKind::Alias(**alias),
            Self::Other(ref other) => **other,
        }
    }
}

/// Each type's kind and dense flags ([`HAS_PARAM`], [`HAS_INFER`], ...), by
/// index, written once when it is interned. Bucket `b` holds `FIRST << b`
/// slots, so the table grows without moving what it holds.
struct Kinds {
    buckets: [OnceLock<Bucket>; BUCKETS],
}

struct Bucket {
    kinds: Box<[OnceLock<StoredKind>]>,
    /// Bit 7 ([`FLAG_INIT`]) marks an initialized slot so flag queries avoid
    /// copying the full [`TyKind`] while still synchronizing with predefined
    /// type initialization.
    flags: Box<[AtomicU8]>,
}

const FIRST: u32 = 64;
const BUCKETS: usize = 26;
/// Exact capacity of [`BUCKETS`] exponentially-sized buckets (`FIRST * (2^BUCKETS - 1)`).
const MAX_TYPES: u32 = FIRST * ((1 << BUCKETS) - 1);
const FLAG_INIT: u8 = 1 << 7;

impl Kinds {
    /// The bucket and slot of index `i`.
    #[inline]
    fn locate(i: u32) -> (usize, usize) {
        let n = i / FIRST + 1;
        let bucket = (31 - n.leading_zeros()) as usize;
        let start = FIRST * ((1 << bucket) - 1);
        (bucket, (i - start) as usize)
    }

    #[inline]
    fn get_kind(&self, i: u32) -> Option<&StoredKind> {
        let (bucket, slot) = Kinds::locate(i);
        self.buckets[bucket].get()?.kinds[slot].get()
    }

    #[inline]
    fn get_flags(&self, i: u32) -> Option<u8> {
        let (bucket, slot) = Kinds::locate(i);
        let value = self.buckets[bucket].get()?.flags[slot].load(Ordering::Acquire);
        (value != 0).then_some(value)
    }

    fn set(&self, i: u32, kind: TyKind, flags: u8) {
        let (bucket, slot) = Kinds::locate(i);
        let b = self.buckets[bucket].get_or_init(|| {
            let len = (FIRST << bucket) as usize;
            Bucket {
                kinds: (0..len).map(|_| OnceLock::new()).collect(),
                flags: (0..len).map(|_| AtomicU8::new(0)).collect(),
            }
        });
        b.kinds[slot]
            .set(StoredKind::new(kind))
            .expect("each type is written once");
        b.flags[slot].store(flags | FLAG_INIT, Ordering::Release);
    }
}

static KINDS: Kinds = Kinds {
    buckets: [const { OnceLock::new() }; BUCKETS],
};

/// The type contains a generic parameter.
const HAS_PARAM: u8 = 1;
/// The type contains an inference variable.
const HAS_INFER: u8 = 2;
/// The type contains an associated type.
const HAS_ALIAS: u8 = 4;
/// The type contains an opaque type.
const HAS_OPAQUE: u8 = 8;
/// The type contains [`Ty::ERROR`].
const HAS_ERROR: u8 = 16;
/// The type contains a function item.
const HAS_FN_DEF: u8 = 32;
/// The type contains a closure or an opaque type, which may hide one.
const HAS_CLOSURE: u8 = 64;

/// Interned in this order, so the constants below are their indices.
const PREDEFINED: [TyKind; 6] = [
    TyKind::Error,
    TyKind::Tuple(&[]),
    TyKind::Bool,
    TyKind::Never,
    TyKind::Char,
    TyKind::Str,
];

#[derive(Default)]
struct ListShard {
    table: HashTable<(u64, &'static [Ty])>,
    storage: StaticSliceArena<Ty>,
}

static INTERNER: LazyLock<Interner> = LazyLock::new(|| {
    let interner = Interner {
        kinds: std::array::from_fn(|_| CachePadded(RwLock::default())),
        lists: std::array::from_fn(|_| CachePadded(RwLock::default())),
        next: AtomicU32::new(0),
    };
    let ints = IntTy::ALL.map(TyKind::Int);
    for kind in PREDEFINED.into_iter().chain(ints) {
        interner.intern(kind, FxBuildHasher.hash_one(kind));
    }
    interner
});

impl Interner {
    /// The index of `kind`, whose hash is `hash`, interning it if it is new.
    fn intern(&self, kind: TyKind, hash: u64) -> u32 {
        let shard = &self.kinds[shard(hash)].0;
        let eq = |&(h, id): &(u64, u32)| {
            h == hash
                && KINDS
                    .get_kind(id)
                    .is_some_and(|stored| stored.kind() == kind)
        };
        // Most calls find the kind, so look under a shared lock first.
        if let Some(&(_, id)) = shard.read().unwrap().find(hash, eq) {
            return id;
        }
        let mut table = shard.write().unwrap();
        // Another thread may have interned it between the two locks.
        if let Some(&(_, id)) = table.find(hash, eq) {
            return id;
        }
        let of = |ty: Ty| KINDS.get_flags(ty.0).unwrap_or(0) & !FLAG_INIT;
        let own = match kind {
            TyKind::Param(_) => HAS_PARAM,
            TyKind::Infer(_) => HAS_INFER,
            TyKind::Alias(_) => HAS_ALIAS,
            TyKind::Opaque(_) => HAS_OPAQUE | HAS_CLOSURE,
            TyKind::Closure(..) => HAS_CLOSURE,
            TyKind::Error => HAS_ERROR,
            TyKind::FnDef(_) => HAS_FN_DEF,
            _ => 0,
        };
        let flags = kind.children().fold(own, |flags, ty| flags | of(ty));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        assert!(id < MAX_TYPES, "more than {MAX_TYPES} types interned");
        // Written before the index is published, so whoever has the
        // index finds it.
        KINDS.set(id, kind, flags);
        table.insert_unique(hash, (hash, id), |&(h, _)| h);
        id
    }

    /// `types`, whose hash is `hash`, interned.
    fn list(&self, types: &[Ty], hash: u64) -> &'static [Ty] {
        let shard = &self.lists[shard(hash)].0;
        let eq = |&(h, list): &(u64, &'static [Ty])| h == hash && list == types;
        if let Some(&(_, list)) = shard.read().unwrap().table.find(hash, eq) {
            return list;
        }
        let mut shard = shard.write().unwrap();
        if let Some(&(_, list)) = shard.table.find(hash, eq) {
            return list;
        }
        let list = shard.storage.alloc(types);
        shard.table.insert_unique(hash, (hash, list), |&(h, _)| h);
        list
    }
}

impl Ty {
    pub const ERROR: Ty = Ty(0);
    pub const UNIT: Ty = Ty(1);
    pub const BOOL: Ty = Ty(2);
    pub const NEVER: Ty = Ty(3);
    pub const CHAR: Ty = Ty(4);
    pub const STR: Ty = Ty(5);

    pub const fn int(int: IntTy) -> Ty {
        Ty(PREDEFINED.len() as u32 + int as u32)
    }

    pub fn float(float: FloatTy) -> Ty {
        Ty::new(TyKind::Float(float))
    }
    pub fn as_float(self) -> Option<FloatTy> {
        if let TyKind::Float(f) = self.kind() {
            Some(f)
        } else {
            None
        }
    }

    /// The type with this kind, interning it if it is new.
    pub fn new(kind: TyKind) -> Ty {
        let hash = FxBuildHasher.hash_one(kind);
        CACHE.with(|cache| {
            let slot = &cache[hash as usize % CACHE_SLOTS];
            let (cached_hash, ty) = slot.get();
            if cached_hash == hash && ty != EMPTY && ty.kind() == kind {
                return ty;
            }
            let ty = Ty(INTERNER.intern(kind, hash));
            slot.set((hash, ty));
            ty
        })
    }

    /// Internal memoization key; never written as an artifact type reference.
    pub(crate) fn flib_cache_key(self) -> u32 {
        self.0
    }

    /// Resolves only a live interner handle returned by a decoder's private cache.
    pub(crate) fn from_flib_cache_key(raw: u32) -> Option<Self> {
        LazyLock::force(&INTERNER);
        (raw < MAX_TYPES)
            .then(|| KINDS.get_kind(raw).map(|_| Self(raw)))
            .flatten()
    }

    // `kind` and the flags are read everywhere, in every crate: inlined,
    // with the slow path apart.
    #[inline]
    pub fn kind(self) -> TyKind {
        match KINDS.get_kind(self.0) {
            Some(kind) => kind.kind(),
            None => self.first_kind(),
        }
    }

    /// The predefined types exist before anything is interned.
    #[cold]
    #[inline(never)]
    fn first_kind(self) -> TyKind {
        LazyLock::force(&INTERNER);
        KINDS
            .get_kind(self.0)
            .expect("types are interned before use")
            .kind()
    }

    #[cold]
    #[inline(never)]
    fn first_flags(self) -> u8 {
        LazyLock::force(&INTERNER);
        KINDS
            .get_flags(self.0)
            .expect("types are interned before use")
    }

    pub fn infer(var: InferVar) -> Ty {
        Ty::new(TyKind::Infer(var))
    }

    pub fn raw_ptr(mutability: Mutability, pointee: Ty) -> Ty {
        Ty::new(TyKind::RawPtr(mutability, pointee))
    }

    /// `types`, interned.
    pub fn list(types: &[Ty]) -> &'static [Ty] {
        if types.is_empty() {
            return &[];
        }
        let hash = FxBuildHasher.hash_one(types);
        LIST_CACHE.with(|cache| {
            let slot = &cache[hash as usize % CACHE_SLOTS];
            let (cached_hash, list) = slot.get();
            if cached_hash == hash && list == types {
                return list;
            }
            let list = INTERNER.list(types, hash);
            slot.set((hash, list));
            list
        })
    }

    pub fn tuple(elements: &[Ty]) -> Ty {
        Ty::new(TyKind::Tuple(Ty::list(elements)))
    }

    pub fn adt(strukt: StructId, name: Symbol, args: &[Ty]) -> Ty {
        Ty::new(TyKind::Adt(AdtId { strukt, name }, Ty::list(args)))
    }

    pub fn closure(id: ClosureId, args: &[Ty]) -> Ty {
        Ty::new(TyKind::Closure(id, Ty::list(args)))
    }

    pub fn param(index: u32, name: Symbol) -> Ty {
        Ty::new(TyKind::Param(ParamTy { index, name }))
    }

    #[inline]
    fn flags(self) -> u8 {
        match KINDS.get_flags(self.0) {
            Some(flags) => flags,
            None => self.first_flags(),
        }
    }

    /// Whether the type mentions a generic parameter.
    #[inline]
    pub fn has_params(self) -> bool {
        self.flags() & HAS_PARAM != 0
    }

    /// Whether the type contains an inference variable.
    #[inline]
    pub fn has_infer(self) -> bool {
        self.flags() & HAS_INFER != 0
    }

    /// Whether the type contains an associated type.
    #[inline]
    pub fn has_aliases(self) -> bool {
        self.flags() & HAS_ALIAS != 0
    }

    pub fn alias(alias: AliasTy) -> Ty {
        Ty::new(TyKind::Alias(alias))
    }

    /// Whether the type contains an opaque type.
    #[inline]
    pub fn has_opaques(self) -> bool {
        self.flags() & HAS_OPAQUE != 0
    }

    /// Whether the type contains an associated or opaque type.
    #[inline]
    pub fn has_aliases_or_opaques(self) -> bool {
        self.flags() & (HAS_ALIAS | HAS_OPAQUE) != 0
    }

    /// Whether the type is or contains [`Ty::ERROR`].
    #[inline]
    pub fn has_error(self) -> bool {
        self.flags() & HAS_ERROR != 0
    }

    /// Whether the type is or contains a function item.
    #[inline]
    pub fn has_function_items(self) -> bool {
        self.flags() & HAS_FN_DEF != 0
    }

    /// Calls `f` with the function or constant that has the body of each
    /// closure and each opaque type in the type.
    pub fn closure_owners(self, f: &mut dyn FnMut(ClosureOwner)) {
        let mut seen = rustc_hash::FxHashSet::default();
        let mut pending = vec![self];
        while let Some(ty) = pending.pop() {
            if ty.flags() & HAS_CLOSURE == 0 || !seen.insert(ty) {
                continue;
            }
            match ty.kind() {
                TyKind::Closure(id, _) => f(id.owner),
                TyKind::Opaque(opaque) => f(ClosureOwner::Function(opaque.function)),
                _ => {}
            }
            pending.extend(ty.children());
        }
    }

    /// The first of [`Ty::closure_owners`], from the outside in.
    pub fn closure_owner(self) -> Option<ClosureOwner> {
        let mut ty = self;
        loop {
            match ty.kind() {
                TyKind::Closure(id, _) => return Some(id.owner),
                TyKind::Opaque(opaque) => return Some(ClosureOwner::Function(opaque.function)),
                _ => ty = ty.children().find(|child| child.has_closures())?,
            }
        }
    }

    /// Whether [`Ty::closure_owners`] finds any.
    #[inline]
    pub fn has_closures(self) -> bool {
        self.flags() & HAS_CLOSURE != 0
    }

    pub fn opaque(opaque: OpaqueTy) -> Ty {
        Ty::new(TyKind::Opaque(opaque))
    }

    /// The type with each opaque type replaced by `f`'s, inside out.
    pub fn map_opaques(self, f: &mut dyn FnMut(OpaqueTy) -> Ty) -> Ty {
        if !self.has_opaques() {
            return self;
        }
        match self.kind() {
            TyKind::Opaque(opaque) => {
                let args = map_interned_list(opaque.args, |t| t.map_opaques(f));
                f(OpaqueTy { args, ..opaque })
            }
            _ => self.map_children(|t| t.map_opaques(f)),
        }
    }

    /// Keep a bounded thread-local cache of pure type substitutions while running `f`.
    pub fn with_substitution_cache<R>(f: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        CACHE_SUBSTITUTIONS.with(|enabled| {
            let _restore = Restore(enabled, enabled.replace(true));
            f()
        })
    }

    /// The type with each generic parameter replaced by its argument in
    /// `args`.
    pub fn subst(self, args: &[Ty]) -> Ty {
        if !self.has_params() {
            return self;
        }
        if let TyKind::Param(param) = self.kind() {
            return args.get(param.index as usize).copied().unwrap_or(Ty::ERROR);
        }
        if args.len() <= SUBSTITUTION_ARGS && CACHE_SUBSTITUTIONS.get() {
            let hash = FxBuildHasher.hash_one((self, args));
            return SUBSTITUTIONS.with(|cache| {
                let slot = &cache[hash as usize % CACHE_SLOTS];
                if let Some(cached) = slot.get()
                    && cached.input == self
                    && &cached.arguments[..usize::from(cached.argument_count)] == args
                {
                    return cached.output;
                }
                let output = self.subst_compound(args);
                let mut arguments = [Ty::ERROR; SUBSTITUTION_ARGS];
                arguments[..args.len()].copy_from_slice(args);
                slot.set(Some(Substitution {
                    argument_count: args.len() as u8,
                    arguments,
                    input: self,
                    output,
                }));
                output
            });
        }
        self.subst_compound(args)
    }

    fn subst_compound(self, args: &[Ty]) -> Ty {
        // Most types have few nodes: walk them without heap scratch.
        let nodes = Cell::new(SUBSTITUTION_NODES);
        if let Some(result) = self.subst_small(args, &nodes) {
            return result;
        }
        // A type is an interned DAG, not a tree. Process every distinct
        // parameter-containing node once, including shared function signatures
        // and generic arguments. The explicit postorder stack also avoids using
        // the call stack for deeply nested types.
        self.subst_cached(args, &mut FxHashMap::default())
    }

    /// Substitutes by recursion, taking one of `nodes` for each node with
    /// parameters. Returns `None` on budget cutoff before interning any
    /// half-substituted parent nodes.
    fn subst_small(self, args: &[Ty], nodes: &Cell<u32>) -> Option<Ty> {
        if !self.has_params() {
            return Some(self);
        }
        let remaining = nodes.get();
        if remaining == 0 {
            return None;
        }
        nodes.set(remaining - 1);
        match self.kind() {
            TyKind::Param(param) => {
                Some(args.get(param.index as usize).copied().unwrap_or(Ty::ERROR))
            }
            _ => self.try_map_children(|ty| ty.subst_small(args, nodes)),
        }
    }

    fn subst_cached(self, args: &[Ty], memo: &mut FxHashMap<Ty, Ty>) -> Ty {
        let mut stack = vec![(self, false)];
        while let Some((ty, ready)) = stack.pop() {
            if !ty.has_params() || memo.contains_key(&ty) {
                continue;
            }
            if !ready {
                stack.push((ty, true));
                stack.extend(ty.children().filter(|t| t.has_params()).map(|t| (t, false)));
                continue;
            }
            let mapped = |t: Ty| {
                if t.has_params() { memo[&t] } else { t }
            };
            let result = ty.subst_node(args, mapped);
            memo.insert(ty, result);
        }
        memo.get(&self).copied().unwrap_or(self)
    }

    /// Rebuild one node after its children have been substituted. Replacement
    /// arguments are returned directly: substituting must be simultaneous.
    fn subst_node(self, args: &[Ty], mapped: impl Fn(Ty) -> Ty) -> Ty {
        match self.kind() {
            TyKind::Param(param) => args.get(param.index as usize).copied().unwrap_or(Ty::ERROR),
            _ => self.map_children(mapped),
        }
    }

    /// `[elem; len]`.
    pub fn array(elem: Ty, len: u64) -> Ty {
        Ty::array_of(elem, Ty::usize_value(len))
    }

    /// `[elem; len]`, with `len` a constant of type `usize`.
    pub fn array_of(elem: Ty, len: Ty) -> Ty {
        Ty::new(TyKind::Array(elem, len))
    }

    /// The constant `bits` of type `ty`.
    pub fn value(ty: Ty, bits: u128) -> Ty {
        Ty::new(TyKind::Value(ConstVal::new(ty, bits)))
    }

    /// The `usize` constant `n`.
    pub fn usize_value(n: u64) -> Ty {
        Ty::value(Ty::int(IntTy::Usize), u128::from(n))
    }

    /// The value of this constant, if it is one.
    pub fn as_value(self) -> Option<ConstVal> {
        match self.kind() {
            TyKind::Value(value) => Some(value),
            _ => None,
        }
    }

    /// The value of this constant of type `usize`, if it is one.
    pub fn as_usize(self) -> Option<u64> {
        self.as_value().map(|v| v.bits() as u64)
    }

    /// The length of an array type, if it is known: always once
    /// monomorphized.
    pub fn array_len(self) -> Option<u64> {
        match self.kind() {
            TyKind::Array(_, len) => len.as_usize(),
            _ => None,
        }
    }

    pub fn slice(elem: Ty) -> Ty {
        Ty::new(TyKind::Slice(elem))
    }

    /// The element type of an array or slice.
    pub fn sequence_elem(self) -> Option<Ty> {
        match self.kind() {
            TyKind::Array(elem, _) | TyKind::Slice(elem) => Some(elem),
            _ => None,
        }
    }

    /// For a function item or pointer type, the type with each type in
    /// it (generic arguments and signature) replaced by `f`'s; any other
    /// type unchanged.
    pub fn map_fn(self, mut f: impl FnMut(Ty) -> Ty) -> Ty {
        match self.kind() {
            TyKind::FnPtr(sig) => {
                let mapped = sig.map(f);
                if mapped == sig {
                    self
                } else {
                    Ty::new(TyKind::FnPtr(mapped))
                }
            }
            TyKind::FnDef(def) => {
                let args = map_interned_list(def.args, &mut f);
                let sig = def.sig.map(f);
                if std::ptr::eq(args, def.args) && sig == def.sig {
                    self
                } else {
                    Ty::new(TyKind::FnDef(FnDefTy { args, sig, ..def }))
                }
            }
            _ => self,
        }
    }

    /// Rebuild this node after mapping its immediate structural children.
    /// This visits type arguments and callable metadata, not stored ADT fields;
    /// drop, layout and region-variance walks keep their own semantic policies.
    pub fn map_children(self, mut f: impl FnMut(Ty) -> Ty) -> Ty {
        let kind = match self.kind() {
            TyKind::Tuple(list) => {
                let mapped = map_interned_list(list, f);
                if std::ptr::eq(mapped, list) {
                    return self;
                }
                TyKind::Tuple(mapped)
            }
            TyKind::Adt(adt, list) => {
                let mapped = map_interned_list(list, f);
                if std::ptr::eq(mapped, list) {
                    return self;
                }
                TyKind::Adt(adt, mapped)
            }
            TyKind::Closure(id, list) => {
                let mapped = map_interned_list(list, f);
                if std::ptr::eq(mapped, list) {
                    return self;
                }
                TyKind::Closure(id, mapped)
            }
            TyKind::Alias(alias) => {
                let mapped = alias.map_args(f);
                if mapped == alias {
                    return self;
                }
                TyKind::Alias(mapped)
            }
            TyKind::Opaque(opaque) => {
                let args = map_interned_list(opaque.args, f);
                if std::ptr::eq(args, opaque.args) {
                    return self;
                }
                TyKind::Opaque(OpaqueTy { args, ..opaque })
            }
            TyKind::RawPtr(m, t) => {
                let mapped = f(t);
                if mapped == t {
                    return self;
                }
                TyKind::RawPtr(m, mapped)
            }
            TyKind::Ref(m, t) => {
                let mapped = f(t);
                if mapped == t {
                    return self;
                }
                TyKind::Ref(m, mapped)
            }
            TyKind::Array(t, len) => {
                let mt = f(t);
                let mlen = f(len);
                if mt == t && mlen == len {
                    return self;
                }
                TyKind::Array(mt, mlen)
            }
            TyKind::Slice(t) => {
                let mapped = f(t);
                if mapped == t {
                    return self;
                }
                TyKind::Slice(mapped)
            }
            TyKind::FnDef(_) | TyKind::FnPtr(_) => return self.map_fn(f),
            TyKind::Dynamic(d) => {
                let mapped = d.map(f);
                if mapped == d {
                    return self;
                }
                TyKind::Dynamic(mapped)
            }
            TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Char
            | TyKind::Str
            | TyKind::CStr
            | TyKind::Param(_)
            | TyKind::Infer(_)
            | TyKind::Value(_)
            | TyKind::Never
            | TyKind::Error => return self,
        };
        Ty::new(kind)
    }

    fn try_map_children(self, mut f: impl FnMut(Ty) -> Option<Ty>) -> Option<Ty> {
        let kind = match self.kind() {
            TyKind::Tuple(list) => {
                let mapped = try_map_interned_list(list, f)?;
                if std::ptr::eq(mapped, list) {
                    return Some(self);
                }
                TyKind::Tuple(mapped)
            }
            TyKind::Adt(adt, list) => {
                let mapped = try_map_interned_list(list, f)?;
                if std::ptr::eq(mapped, list) {
                    return Some(self);
                }
                TyKind::Adt(adt, mapped)
            }
            TyKind::Closure(id, list) => {
                let mapped = try_map_interned_list(list, f)?;
                if std::ptr::eq(mapped, list) {
                    return Some(self);
                }
                TyKind::Closure(id, mapped)
            }
            TyKind::Alias(alias) => {
                let mapped = alias.try_map_args(f)?;
                if mapped == alias {
                    return Some(self);
                }
                TyKind::Alias(mapped)
            }
            TyKind::Opaque(opaque) => {
                let args = try_map_interned_list(opaque.args, f)?;
                if std::ptr::eq(args, opaque.args) {
                    return Some(self);
                }
                TyKind::Opaque(OpaqueTy { args, ..opaque })
            }
            TyKind::RawPtr(m, t) => {
                let mapped = f(t)?;
                if mapped == t {
                    return Some(self);
                }
                TyKind::RawPtr(m, mapped)
            }
            TyKind::Ref(m, t) => {
                let mapped = f(t)?;
                if mapped == t {
                    return Some(self);
                }
                TyKind::Ref(m, mapped)
            }
            TyKind::Array(t, len) => {
                let mt = f(t)?;
                let mlen = f(len)?;
                if mt == t && mlen == len {
                    return Some(self);
                }
                TyKind::Array(mt, mlen)
            }
            TyKind::Slice(t) => {
                let mapped = f(t)?;
                if mapped == t {
                    return Some(self);
                }
                TyKind::Slice(mapped)
            }
            TyKind::FnPtr(sig) => {
                let mapped = sig.try_map(f)?;
                if mapped == sig {
                    return Some(self);
                }
                TyKind::FnPtr(mapped)
            }
            TyKind::FnDef(def) => {
                let args = try_map_interned_list(def.args, &mut f)?;
                let sig = def.sig.try_map(f)?;
                if std::ptr::eq(args, def.args) && sig == def.sig {
                    return Some(self);
                }
                TyKind::FnDef(FnDefTy { args, sig, ..def })
            }
            TyKind::Dynamic(d) => {
                let mapped = d.try_map(f)?;
                if mapped == d {
                    return Some(self);
                }
                TyKind::Dynamic(mapped)
            }
            TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Char
            | TyKind::Str
            | TyKind::CStr
            | TyKind::Param(_)
            | TyKind::Infer(_)
            | TyKind::Value(_)
            | TyKind::Never
            | TyKind::Error => return Some(self),
        };
        Some(Ty::new(kind))
    }

    /// The types directly inside this one.
    pub fn children(self) -> impl Iterator<Item = Ty> + Clone {
        self.kind().children()
    }

    /// The signature of a function item or pointer type.
    pub fn fn_sig(self) -> Option<FnSigTy> {
        match self.kind() {
            TyKind::FnPtr(sig) => Some(sig),
            TyKind::FnDef(def) => Some(def.sig),
            _ => None,
        }
    }

    /// Whether this is a primitive DST terminal. Structural wrappers need
    /// `Signatures::is_unsized`, which follows their resolved tail fields.
    pub fn is_unsized(self) -> bool {
        matches!(
            self.kind(),
            TyKind::Slice(_) | TyKind::Str | TyKind::CStr | TyKind::Dynamic(_)
        )
    }

    /// Whether the type is a trait object.
    pub fn is_dyn(self) -> bool {
        matches!(self.kind(), TyKind::Dynamic(_))
    }

    /// The integer type, if this is one.
    pub fn as_int(self) -> Option<IntTy> {
        match self.kind() {
            TyKind::Int(int) => Some(int),
            _ => None,
        }
    }

    /// The integer type a scalar is held as: an integer's own, `u32` for
    /// a `char`.
    pub fn scalar_int(self) -> Option<IntTy> {
        match self.kind() {
            TyKind::Int(int) => Some(int),
            TyKind::Char => Some(IntTy::U32),
            _ => None,
        }
    }

    pub fn is_signed_int(self) -> bool {
        self.as_int().is_some_and(IntTy::is_signed)
    }

    /// `*const T`, `*mut T`, `&T` or `&mut T`.
    pub fn is_pointer(self) -> bool {
        matches!(self.kind(), TyKind::RawPtr(..) | TyKind::Ref(..))
    }
}

impl TyKind {
    fn children(self) -> impl Iterator<Item = Ty> + Clone {
        let mut inline = [None; 2];
        let (first, second): (&'static [Ty], &'static [Ty]) = match self {
            TyKind::Tuple(list) | TyKind::Adt(_, list) | TyKind::Closure(_, list) => (list, &[]),
            TyKind::Alias(alias) => (alias.args, alias.family_args),
            TyKind::Opaque(opaque) => (opaque.args, &[]),
            TyKind::RawPtr(_, t) | TyKind::Ref(_, t) | TyKind::Slice(t) => {
                inline[0] = Some(t);
                (&[], &[])
            }
            TyKind::Array(t, len) => {
                inline = [Some(t), Some(len)];
                (&[], &[])
            }
            TyKind::FnPtr(sig) => (sig.inputs_output, &[]),
            TyKind::FnDef(def) => (def.args, def.sig.inputs_output),
            TyKind::Dynamic(d) => {
                inline = [d.callable, d.quantified];
                (d.args, d.assoc_tys)
            }
            _ => (&[], &[]),
        };
        let (captures, projections) = match self {
            TyKind::FnPtr(sig) => sig.regions,
            TyKind::FnDef(def) => def.sig.regions,
            _ => None,
        }
        .map_or((&[][..], &[][..]), |r| (r.types, r.projections));
        let projected = projections
            .iter()
            .flat_map(|p| p.alias.args.iter().chain(p.alias.family_args));
        inline.into_iter().flatten().chain(
            first
                .iter()
                .chain(second)
                .chain(captures)
                .chain(projected)
                .copied(),
        )
    }
}

/// Maps a list using stack scratch for the common short-list case.
/// Recursive mappings get independent scratch, so no borrow or lock spans `f`.
pub fn map_list(list: &[Ty], f: impl FnMut(Ty) -> Ty) -> &'static [Ty] {
    intern_types(list.iter().copied().map(f))
}

/// Maps an already-interned list, returning `list` directly without hashing or
/// locking when every element maps to itself.
fn map_interned_list(list: &'static [Ty], mut f: impl FnMut(Ty) -> Ty) -> &'static [Ty] {
    let mut short = [Ty::ERROR; 16];
    let mut long = Vec::new();
    let mut changed = false;
    for (i, &orig) in list.iter().enumerate() {
        let mapped = f(orig);
        changed |= mapped != orig;
        if i < short.len() {
            short[i] = mapped;
        } else {
            if long.is_empty() {
                long.reserve(list.len());
                long.extend_from_slice(&short);
            }
            long.push(mapped);
        }
    }
    if !changed {
        return list;
    }
    if list.len() <= short.len() {
        Ty::list(&short[..list.len()])
    } else {
        Ty::list(&long)
    }
}

fn try_map_interned_list(
    list: &'static [Ty],
    mut f: impl FnMut(Ty) -> Option<Ty>,
) -> Option<&'static [Ty]> {
    let mut short = [Ty::ERROR; 16];
    let mut long = Vec::new();
    let mut changed = false;
    for (i, &orig) in list.iter().enumerate() {
        let mapped = f(orig)?;
        changed |= mapped != orig;
        if i < short.len() {
            short[i] = mapped;
        } else {
            if long.is_empty() {
                long.reserve(list.len());
                long.extend_from_slice(&short);
            }
            long.push(mapped);
        }
    }
    if !changed {
        return Some(list);
    }
    Some(if list.len() <= short.len() {
        Ty::list(&short[..list.len()])
    } else {
        Ty::list(&long)
    })
}

fn intern_types(types: impl Iterator<Item = Ty>) -> &'static [Ty] {
    let capacity = types.size_hint().0;
    let mut short = [Ty::ERROR; 16];
    let mut count = 0;
    let mut long = Vec::new();
    for ty in types {
        if count < short.len() {
            short[count] = ty;
        } else {
            if long.is_empty() {
                long.reserve(capacity.max(short.len() + 1));
                long.extend_from_slice(&short);
            }
            long.push(ty);
        }
        count += 1;
    }
    if count <= short.len() {
        Ty::list(&short[..count])
    } else {
        Ty::list(&long)
    }
}

/// Each of `list` substituted with `args`.
pub fn subst_list(list: &[Ty], args: &[Ty]) -> Vec<Ty> {
    list.iter().map(|t| t.subst(args)).collect()
}

impl fmt::Debug for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ty({self})")
    }
}

impl IntTy {
    pub const ALL: [IntTy; 12] = [
        IntTy::I8,
        IntTy::I16,
        IntTy::I32,
        IntTy::I64,
        IntTy::I128,
        IntTy::Isize,
        IntTy::U8,
        IntTy::U16,
        IntTy::U32,
        IntTy::U64,
        IntTy::U128,
        IntTy::Usize,
    ];

    pub fn is_signed(self) -> bool {
        matches!(
            self,
            IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64 | IntTy::I128 | IntTy::Isize
        )
    }

    /// Width in bits. Both targets flux supports are 64-bit, so `isize`
    /// and `usize` are 64 bits wide.
    pub fn bits(self) -> u32 {
        match self {
            IntTy::I8 | IntTy::U8 => 8,
            IntTy::I16 | IntTy::U16 => 16,
            IntTy::I32 | IntTy::U32 => 32,
            IntTy::I64 | IntTy::U64 | IntTy::Isize | IntTy::Usize => 64,
            IntTy::I128 | IntTy::U128 => 128,
        }
    }

    /// The largest value, as an unsigned magnitude.
    pub fn max(self) -> u128 {
        let bits = self.bits() - u32::from(self.is_signed());
        if bits == 128 {
            u128::MAX
        } else {
            (1u128 << bits) - 1
        }
    }

    pub fn name(self) -> Symbol {
        match self {
            IntTy::I8 => sym::i8,
            IntTy::I16 => sym::i16,
            IntTy::I32 => sym::i32,
            IntTy::I64 => sym::i64,
            IntTy::I128 => sym::i128,
            IntTy::Isize => sym::isize,
            IntTy::U8 => sym::u8,
            IntTy::U16 => sym::u16,
            IntTy::U32 => sym::u32,
            IntTy::U64 => sym::u64,
            IntTy::U128 => sym::u128,
            IntTy::Usize => sym::usize,
        }
    }

    pub fn from_name(name: Symbol) -> Option<IntTy> {
        IntTy::ALL.into_iter().find(|ty| ty.name() == name)
    }
}

/// Type arguments written in diagnostics for an ADT with a default allocator.
pub fn adt_display_args(strukt: StructId, args: GenericArgs) -> GenericArgs {
    match args {
        [prefix @ .., allocator]
            if matches!(allocator.kind(), TyKind::Adt(global, [])
                if flux_hir::has_default_global(strukt, global.strukt)) =>
        {
            prefix
        }
        _ => args,
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            TyKind::Int(int) => write!(f, "{}", int.name()),
            TyKind::Float(float) => write!(f, "{}", float.name()),
            TyKind::Bool => f.write_str("bool"),
            TyKind::Tuple([one]) => write!(f, "({one},)"),
            TyKind::Tuple(elements) => {
                f.write_str("(")?;
                for (i, element) in elements.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{element}")?;
                }
                f.write_str(")")
            }
            TyKind::Adt(adt, []) => write!(f, "{}", adt.name),
            TyKind::Adt(adt, args) => {
                if let [value] = args
                    && flux_hir::is_atomic_storage(adt.strukt)
                {
                    match value.kind() {
                        TyKind::RawPtr(Mutability::Mut, element) => {
                            return write!(f, "AtomicPtr<{element}>");
                        }
                        TyKind::Bool => return f.write_str("AtomicBool"),
                        TyKind::Int(integer) => {
                            let (prefix, rest) = integer.name().as_str().split_at(1);
                            return write!(
                                f,
                                "Atomic{}{rest}",
                                if prefix == "i" { "I" } else { "U" }
                            );
                        }
                        _ => {}
                    }
                }
                let args = adt_display_args(adt.strukt, args);
                if args.is_empty() {
                    return write!(f, "{}", adt.name);
                }
                write!(f, "{}<", adt.name)?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{arg}")?;
                }
                f.write_str(">")
            }
            TyKind::Param(param) => write!(f, "{}", param.name),
            TyKind::Opaque(opaque) => write!(f, "{}", opaque.name),
            TyKind::Alias(alias) => {
                write!(f, "<{} as {}", alias.args[0], alias.trait_name)?;
                if alias.args.len() > 1 {
                    let args: Vec<String> = alias.args[1..].iter().map(Ty::to_string).collect();
                    write!(f, "<{}>", args.join(", "))?;
                }
                write!(f, ">::{}", alias.name)?;
                if alias.family_lifetimes != 0 || !alias.family_args.is_empty() {
                    let args: Vec<String> =
                        std::iter::repeat_n("'_".to_owned(), alias.family_lifetimes as usize)
                            .chain(alias.family_args.iter().map(Ty::to_string))
                            .collect();
                    write!(f, "<{}>", args.join(", "))?;
                }
                Ok(())
            }
            TyKind::Never => f.write_str("!"),
            TyKind::RawPtr(Mutability::Not, pointee) => write!(f, "*const {pointee}"),
            TyKind::RawPtr(Mutability::Mut, pointee) => write!(f, "*mut {pointee}"),
            TyKind::Ref(Mutability::Not, pointee) => write!(f, "&{pointee}"),
            TyKind::Ref(Mutability::Mut, pointee) => write!(f, "&mut {pointee}"),
            TyKind::Array(elem, len) => write!(f, "[{elem}; {len}]"),
            TyKind::Slice(elem) => write!(f, "[{elem}]"),
            TyKind::CStr => f.write_str("CStr"),
            TyKind::Char => f.write_str("char"),
            TyKind::Str => f.write_str("str"),
            TyKind::FnPtr(sig) => write_sig(f, sig),
            TyKind::FnDef(def) => {
                write_sig(f, def.sig)?;
                write!(f, " {{{}", def.name)?;
                if !def.args.is_empty() {
                    let args: Vec<String> = def.args.iter().map(Ty::to_string).collect();
                    write!(f, "::<{}>", args.join(", "))?;
                }
                f.write_str("}")
            }
            TyKind::Closure(..) => f.write_str("{closure}"),
            TyKind::Dynamic(d) => f.write_str(&describe_dyn(d, &mut |ty| ty.to_string())),
            TyKind::Infer(_) => f.write_str("_"),
            TyKind::Value(value) => write!(f, "{value}"),
            TyKind::Error => f.write_str("{error}"),
        }
    }
}

/// `dyn Tr<A, Out = B>` as rustc writes it, and `dyn Fn(A) -> B` for
/// the `Fn`-family traits, with `describe` naming the types in it.
pub fn describe_dyn(d: DynTy, describe: &mut dyn FnMut(Ty) -> String) -> String {
    static OUTPUT_SYM: LazyLock<Symbol> = LazyLock::new(|| Symbol::intern("Output"));
    let name = d.name.as_str();
    // The traits with call syntax are the ones that give `Output`.
    let output = d.assoc(*OUTPUT_SYM);
    let mut text = if matches!(name, "Fn" | "FnMut" | "FnOnce")
        && let Some(output) = output
        && let [params] = d.args
        && let TyKind::Tuple(params) = params.kind()
    {
        let params: Vec<String> = params.iter().map(|&ty| describe(ty)).collect();
        let output = match describe(output) {
            unit if unit == "()" => String::new(),
            output => format!(" -> {output}"),
        };
        format!("dyn {name}({}){output}", params.join(", "))
    } else {
        let mut parts: Vec<String> = d.args.iter().map(|&ty| describe(ty)).collect();
        for (name, &ty) in d.assoc_names.iter().zip(d.assoc_tys) {
            parts.push(format!("{name} = {}", describe(ty)));
        }
        match parts.as_slice() {
            [] => format!("dyn {name}"),
            _ => format!("dyn {name}<{}>", parts.join(", ")),
        }
    };
    // Like rustc, which gives them in alphabetical order.
    let mut auto_traits: Vec<_> = d.auto_traits.iter().map(|t| t.name.as_str()).collect();
    auto_traits.sort_unstable();
    for name in auto_traits {
        text.push_str(" + ");
        text.push_str(name);
    }
    text
}

/// `fn(A, B) -> R`, with `unsafe` before it if it is, and without the
/// return type if it is `()`.
fn write_sig(f: &mut fmt::Formatter<'_>, sig: FnSigTy) -> fmt::Result {
    if sig.is_unsafe {
        f.write_str("unsafe ")?;
    }
    if sig.abi != flux_hir::Abi::Rust {
        write!(f, "extern \"{}\" ", sig.abi.name())?;
    }
    let mut params: Vec<String> = sig.params().iter().map(Ty::to_string).collect();
    if sig.is_variadic {
        params.push("...".into());
    }
    write!(f, "fn({})", params.join(", "))?;
    if sig.ret() != Ty::UNIT {
        write!(f, " -> {}", sig.ret())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_callable_types_participate_in_folding_and_flags() {
        let parameter = Ty::param(0, Symbol::intern("Captured"));
        let recipe = FnPtrRegions::intern(0, 0, &[vec![], vec![]], &[parameter]);
        let pointer = Ty::new(TyKind::FnPtr(FnSigTy {
            regions: Some(recipe),
            ..FnSigTy::new(&[Ty::UNIT], Ty::UNIT, false)
        }));
        assert!(pointer.has_params());
        let replaced = pointer.subst(&[Ty::STR]);
        assert!(!replaced.has_params());
        let sig = replaced.fn_sig().unwrap();
        assert_eq!(sig.regions.unwrap().types, &[Ty::STR]);
        assert_eq!(sig.params(), &[Ty::UNIT]);
        assert_eq!(pointer.map_children(|ty| ty), pointer);
    }

    #[test]
    fn substitution_memoizes_shared_nodes_and_is_simultaneous() {
        let p = Ty::param(0, Symbol::intern("GraphP"));
        let q = Ty::param(1, Symbol::intern("GraphQ"));
        let mut input = p;
        let mut expected = q;
        let mut nodes = vec![(input, expected)];
        for _ in 0..4096 {
            input = Ty::tuple(&[input, input]);
            expected = Ty::tuple(&[expected, expected]);
            nodes.push((input, expected));
        }
        let mut memo = FxHashMap::default();
        assert_eq!(input.subst_cached(&[q, Ty::BOOL], &mut memo), expected);
        // Exactly one cached result per reachable parameter-containing node;
        // the replacement q must not itself be substituted to bool.
        assert_eq!(memo.len(), nodes.len());
        for (before, after) in nodes {
            assert_eq!(memo[&before], after);
        }
        assert_eq!(q.subst(&[]), Ty::ERROR);
        let sig = FnSigTy::new(&[input, input], input, true);
        let f = Ty::new(TyKind::FnPtr(sig));
        let mapped = f.subst(&[q]);
        assert_eq!(
            mapped.fn_sig(),
            Some(FnSigTy::new(&[expected, expected], expected, true))
        );
        assert!(std::ptr::eq(
            mapped.fn_sig().unwrap().inputs_output,
            Ty::list(&[expected, expected, expected])
        ));
    }

    #[test]
    fn scoped_substitution_cache_preserves_argument_order_and_missing_arguments() {
        let first = Ty::param(0, Symbol::intern("First"));
        let second = Ty::param(1, Symbol::intern("Second"));
        let input = Ty::tuple(&[Ty::tuple(&[first]), second]);
        let cases: &[&[Ty]] = &[&[Ty::BOOL, Ty::STR], &[Ty::STR, Ty::BOOL], &[Ty::BOOL]];
        let expected: Vec<_> = cases.iter().map(|args| input.subst(args)).collect();

        Ty::with_substitution_cache(|| {
            for _ in 0..2 {
                for (args, &expected) in cases.iter().zip(&expected) {
                    assert_eq!(input.subst(args), expected);
                }
            }
        });
    }

    #[test]
    fn mapped_lists_cover_inline_spill_and_recursive_cases() {
        let param = Ty::param(0, Symbol::intern("ListParam"));
        for len in [0, 1, 16, 17, 40] {
            let input = vec![param; len];
            let tuple = Ty::tuple(&input);
            let mapped = tuple.subst(&[Ty::BOOL]);
            assert_eq!(mapped, Ty::tuple(&vec![Ty::BOOL; len]));
            assert_eq!(mapped.children().collect::<Vec<_>>(), vec![Ty::BOOL; len]);
            assert!(std::ptr::eq(map_list(&input, |t| t), Ty::list(&input)));
        }
        let nested = Ty::tuple(&[Ty::tuple(&[param]), Ty::array_of(param, param)]);
        assert_eq!(
            nested.subst(&[Ty::BOOL]),
            Ty::tuple(&[Ty::tuple(&[Ty::BOOL]), Ty::array_of(Ty::BOOL, Ty::BOOL)])
        );
        let sig = FnSigTy::new(&[param; 16], param, true).map(|t| t.subst(&[Ty::BOOL]));
        assert_eq!(sig.params(), &[Ty::BOOL; 16]);
        assert_eq!(sig.ret(), Ty::BOOL);
        assert!(sig.is_unsafe);
    }

    #[test]
    fn children_are_the_types_mapped() {
        use std::collections::HashSet;
        // Each type names every parameter in a place of its own.
        let name = Symbol::intern("Place");
        let p = |i: u32| Ty::param(i, name);
        let alias = AliasTy {
            trait_: TraitId::from_raw(0),
            trait_name: name,
            name,
            args: Ty::list(&[p(0)]),
            owner_lifetimes: 0,
            family_lifetimes: 0,
            family_args: Ty::list(&[p(1)]),
        };
        let pointer = FnSigTy {
            regions: Some(FnPtrRegions::intern_with_projections(
                0,
                0,
                &[vec![], vec![]],
                &[p(2)],
                &[(alias, vec![])],
            )),
            ..FnSigTy::new(&[p(3)], p(4), false)
        };
        let types = [
            Ty::tuple(&[p(0), p(1)]),
            Ty::adt(StructId::from_raw(0), name, &[p(0), p(1)]),
            Ty::array_of(p(0), p(1)),
            Ty::slice(p(0)),
            Ty::raw_ptr(Mutability::Not, p(0)),
            Ty::alias(alias),
            Ty::new(TyKind::FnPtr(pointer)),
            Ty::opaque(OpaqueTy {
                function: FunctionId::from_raw(0),
                index: 0,
                name,
                args: Ty::list(&[p(0)]),
                lifetimes: 0,
            }),
            Ty::new(TyKind::Dynamic(DynTy {
                callable: Some(Ty::slice(p(0))),
                quantified: Some(Ty::slice(p(1))),
                auto_traits: object_auto_traits(&[]),
                trait_: TraitId::from_raw(0),
                name,
                args: Ty::list(&[p(2)]),
                assoc_traits: trait_id_list(&[TraitId::from_raw(0)]),
                assoc_names: symbol_list(&[name]),
                assoc_tys: Ty::list(&[p(3)]),
            })),
        ];
        for ty in types {
            let mut mapped = HashSet::new();
            ty.map_children(|child| {
                mapped.insert(child);
                child
            });
            assert_eq!(ty.children().collect::<HashSet<_>>(), mapped, "{ty}");
        }
    }

    #[test]
    fn children_preserve_order_for_inline_and_split_lists() {
        let args = Ty::list(&[Ty::BOOL, Ty::CHAR]);
        let sig = FnSigTy::new(&[Ty::STR], Ty::UNIT, false);
        let def = Ty::new(TyKind::FnDef(FnDefTy {
            function: FunctionId::from_raw(0),
            name: Symbol::intern("child_fn"),
            args,
            owner_lifetimes: 0,
            early_lifetimes: 0,
            sig,
        }));
        assert!(def.has_function_items());
        assert!(Ty::tuple(&[Ty::BOOL, def]).has_function_items());
        assert!(!Ty::new(TyKind::FnPtr(sig)).has_function_items());
        assert_eq!(
            def.children().collect::<Vec<_>>(),
            [Ty::BOOL, Ty::CHAR, Ty::STR, Ty::UNIT]
        );
        assert_eq!(
            Ty::array_of(Ty::CHAR, Ty::BOOL)
                .children()
                .collect::<Vec<_>>(),
            [Ty::CHAR, Ty::BOOL]
        );
        assert_eq!(
            Ty::raw_ptr(Mutability::Not, Ty::STR)
                .children()
                .collect::<Vec<_>>(),
            [Ty::STR]
        );
        assert_eq!(Ty::BOOL.children().count(), 0);
        let names = [Symbol::intern("ListAssocA"), Symbol::intern("ListAssocB")];
        assert!(std::ptr::eq(symbol_list(&names), symbol_list(&names)));
    }

    #[test]
    fn interned_slots_stay_compact() {
        assert!(size_of::<OnceLock<StoredKind>>() <= size_of::<OnceLock<TyKind>>() / 2);
    }

    #[test]
    fn interning() {
        assert_eq!(Ty::new(TyKind::Bool), Ty::BOOL);
        assert_eq!(Ty::new(TyKind::Int(IntTy::U16)), Ty::int(IntTy::U16));
        assert_eq!(Ty::int(IntTy::Usize).kind(), TyKind::Int(IntTy::Usize));
        let p = Ty::raw_ptr(Mutability::Not, Ty::int(IntTy::I8));
        assert_eq!(p, Ty::raw_ptr(Mutability::Not, Ty::int(IntTy::I8)));
        assert_ne!(p, Ty::raw_ptr(Mutability::Mut, Ty::int(IntTy::I8)));
        assert_eq!(p.to_string(), "*const i8");
        assert_eq!(Ty::tuple(&[]), Ty::UNIT);
        let pair = Ty::tuple(&[Ty::BOOL, p]);
        assert_eq!(pair, Ty::tuple(&[Ty::BOOL, p]));
        assert_eq!(pair.to_string(), "(bool, *const i8)");
        assert_eq!(Ty::tuple(&[Ty::BOOL]).to_string(), "(bool,)");
    }

    #[test]
    fn identity_map_short_circuits_and_capacity_bounds_hold() {
        let p = Ty::param(0, Symbol::intern("ShortCircuitP"));
        let tuple = Ty::tuple(&[p, Ty::BOOL]);
        assert!(tuple.has_params());
        assert!(!tuple.has_infer());
        assert!(!tuple.has_aliases());
        assert!(!tuple.has_opaques());
        assert!(!tuple.has_error());
        assert_eq!(tuple.map_children(|t| t), tuple);
        let TyKind::Tuple(orig_list) = tuple.kind() else {
            unreachable!()
        };
        let mapped_sig = FnSigTy::new(&[p, Ty::BOOL], Ty::UNIT, false);
        let same_sig = mapped_sig.map(|t| t);
        assert!(std::ptr::eq(
            same_sig.inputs_output,
            mapped_sig.inputs_output
        ));
        assert!(std::ptr::eq(map_interned_list(orig_list, |t| t), orig_list));

        // Verify bucket locator at the exact MAX_TYPES - 1 boundary never goes OOB.
        const { assert!(MAX_TYPES < EMPTY.0) };
        let (bucket, slot) = Kinds::locate(MAX_TYPES - 1);
        assert_eq!(bucket, BUCKETS - 1);
        assert_eq!(slot, ((FIRST << (BUCKETS - 1)) - 1) as usize);
    }
}
