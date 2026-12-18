//! MIR to keel IR.
//!
//! keel has no aggregate values, so a tuple or struct is split into its
//! scalar *leaves*, in field order, each a keel variable of its own: a
//! local of type `(i32, (bool, u64))` is three variables, and a field is a
//! range of its local's leaves. A local that is borrowed needs an address
//! instead, so it lives in a stack slot, laid out as rustc lays its type
//! out ([`flux_mir::layout`]); so does whatever a pointer points to.
//! Small Rust aggregates cross calls as one argument per leaf; larger
//! scalar aggregates use a private by-value snapshot after sixteen leaves. A function returning
//! two or more leaves returns them as keel results when each gets a register
//! of its own (`abi::register_results`), and otherwise through memory the
//! caller provides (`sret`), laid out as a C struct of the leaves, which keel
//! returns in registers where the platform allows. Native C signatures instead describe
//! aggregates with their physical layout through Keel `ByVal` and `Sret`.
//!
//! An enum's leaves are its discriminant, of its `repr` type (`isize`
//! without one), then the fields of each of its variants in turn: only
//! the variant it holds has meaningful leaves. In memory, its variants
//! share their bytes, so storing one stores only the fields of the
//! variant its discriminant says (a `switch` where several variants have
//! fields), then its tag, which loading decodes: a direct tag is
//! extended, a niche (`Option<&T>`'s null) compared with the values it
//! gives other variants.
//!
//! A value that contains an array (a *memory* type) is indexed at run
//! time, so it always lives in memory: its locals are stack slots, and
//! its value is the address of one, whose bytes are copied where it is
//! assigned. It crosses calls as that address, which the callee copies,
//! and is returned through `sret` memory laid out as the value is. A
//! reference to a slice is two leaves, the address of its first element
//! and its length.

mod abi;
mod call;
mod const_data;
mod deferred_copy;
mod entry;
mod enum_leaves;
mod instances;
mod lazy;
mod library_collection;
mod library_ir;
mod mangle;
pub(crate) use mangle::{CLOSURE_OWNER_CHARS, CLOSURE_TAG};
mod neon_asm;
mod pool;
mod reuse;
mod simd;
mod storage;
pub use lazy::{SummaryRecord, lower_summarized};
pub use library_ir::{LibraryCode, LibraryEdit, closure_source_positions};
pub use pool::{SharedLowering, expect_program, share_instances};
pub use reuse::{COVERED, ProgramReuse, StoreSummaries, StoredSummaries, enable as enable_reuse};
mod popped_payload;
mod push_slots;
mod reachability;
mod shapes;
mod shared;
mod string_membership;
mod uninit;
mod unwind;
use abi::{
    Argument, Convention, Return, attrs, c_signature, check_c_abi, default_target, is_aarch64,
    is_apple, is_x86_64, signature,
};
use const_data::ReferencedStorage;
use entry::build_entry_point;
use mangle::{
    Naming, QuerySymbols, Symbols, build_inline_copy, content_symbol, data_key, definition_symbol,
    encode_type, generic_instance, instance_symbol, link_section, mangle, owns_instance,
    owns_static, pointer_intrinsic_wrapper, redirect_small_import_calls, runtime_fallback,
    small_import_body, used_inline_copies,
};
use storage::{MemoryStorage, Storage, forwarded_write_parameter, memory_storage};
use unwind::Call;
pub(crate) use unwind::PERSONALITY as UNWIND_PERSONALITY;

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

use flux_arena::{SliceId, SlicePool};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};

use flux_hir::{Diagnostic, FunctionId, Hir, ImplTarget, Owner};
use flux_mir::layout::{Layouts, Shape, TagEncoding};
use flux_mir::mono::Instance;
use flux_mir::{
    AggregateKind, AssertMessage, BinOp, Body, Constant, FileMir, Local, Operand, Place, PlaceTy,
    ProjectionElem, Rvalue, StatementKind, TerminatorKind, UnOp,
};
use flux_ty::{
    FnSig, GenericArgs, IntTy, Mutability, Predicate, Signatures, TraitRef, Ty, TyKind, TypedFile,
};
use flux_ty_ir::query_identity;
use flux_ty_ir::type_identity::{DefinitionKeys, DefinitionOrdinalPrefix};
use keel_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use keel_ir::ConvertOp;
use keel_ir::{
    AbiParam, ArgExt, Block, BlockCall, CallConv, DataInit, DataItem, DataObject, FuncDecl,
    FuncRef, Function, FunctionAttrs, IntCC, Intrinsic, Layout, MemoryFlags, Module, Purpose,
    Signature, Target, Type, Value,
};

// Scalar values and fat pointers stay on the stack; large aggregates spill.
type Values = SmallVec<[Value; 4]>;
type TypeLeaves = SmallVec<[Ty; 4]>;

/// The keel module for a type-checked program and its MIR, `core`
/// included: one function per instance of a function the program needs.
/// An error if a generic function needs instances of itself without end.
pub fn lower_module(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
) -> Result<Module, Vec<Diagnostic>> {
    lower_inner(hir, typed, mir, LowerOptions::default()).map(|lowered| lowered.module)
}

/// Time spent in parts of lowering, for `--timings`. `substitute` and
/// `validate` cover the calling thread, not the workers beside it. Lowering MIR
/// to keel IR is the rest of the call.
#[derive(Default, Debug)]
pub struct LoweringTimings {
    /// Discovering native roots from interfaces and their MIR templates.
    pub roots: std::time::Duration,
    /// Finding every concrete instance reachable from the roots.
    pub collect: std::time::Duration,
    /// Substituting each instance's generic arguments into its MIR body.
    pub substitute: std::time::Duration,
    /// Checking each substituted body with the MIR validator.
    pub validate: std::time::Duration,
    /// Validating C ABI signatures and call sites.
    pub native_abi: std::time::Duration,
    /// Preparing native declarations, statics, and instance ownership.
    pub native_inputs: std::time::Duration,
    /// Reading the summaries that the last build of a whole program kept.
    pub summaries: std::time::Duration,
    /// Putting a whole program's module together from lowered definitions
    /// and summaries.
    pub assemble: std::time::Duration,
    /// Instances that kept the summaries of the last build, and all of them.
    pub reused: Option<(usize, usize)>,
    /// Instances whose bodies the collection read, and all of them, if it
    /// could take the others from the last build.
    pub scanned: Option<(usize, usize)>,
}

/// [`lower_module`] or [`lower_crate`], recording [`LoweringTimings`].
///
/// # Errors
///
/// Returns the same diagnostics as the untimed entry points.
pub fn lower_with_timings(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Option<Compilation<'_>>,
    timings: &mut LoweringTimings,
) -> Result<Module, Vec<Diagnostic>> {
    lower_with_requirements_and_timings(hir, typed, mir, compilation, timings)
        .map(|lowered| lowered.module)
}

/// Lower one artifact with its dependencies and record the lowering phases.
///
/// # Errors
/// Returns the same diagnostics as the untimed entry points.
pub fn lower_with_requirements_and_timings(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Option<Compilation<'_>>,
    timings: &mut LoweringTimings,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            compilation,
            timings: Some(timings),
            ..LowerOptions::default()
        },
    )
}

/// Which crate an object defines. Dependencies supply their own non-generic code.
#[derive(Debug, Clone, Copy)]
pub enum OutputKind {
    /// Emits the entry point, local code and required embedded-library code.
    Executable,
    /// Emits this crate's non-generic definitions without a C entry point.
    Library(flux_hir::CrateId),
    /// Emits every monomorphic function and static in the trusted built-in prefix.
    BuiltinSuite,
    /// Owns concrete code reached from checked dependency instance requirements.
    DependencySpecializations,
}

/// Stable identities and ownership for a separately compiled object.
#[derive(Debug, Clone, Copy)]
pub struct Compilation<'a> {
    /// Selects the owning library crate or the executable entry point.
    pub kind: OutputKind,
    /// Exact fingerprints for source and loaded crates, shared by all objects.
    /// Artifact compatibility and freshness must already have been checked.
    pub crate_hashes: &'a [(flux_hir::CrateId, [u8; 32])],
    /// Crates whose non-generic definitions come from separately linked objects.
    /// Each listed crate's object must be supplied to [`crate::link_objects`].
    pub imported: &'a [flux_hir::CrateId],
    /// A separately linked trusted suite supplies built-in non-generic definitions.
    /// Concrete generic instances still use shared weak ODR linkage.
    pub builtin_object: bool,
    /// Functions required by loaded MIR, shared with type and MIR checking.
    /// Only monomorphic bodies become explicit roots; generic instances are
    /// collected from calls with their concrete arguments.
    pub required_functions: &'a [FunctionId],
    /// Concrete calls required by dependency objects, retaining generic arguments.
    /// These come from each object's actual monomorphization traversal.
    pub required_instances: &'a [Instance],
    /// An unoptimized library leaves the generic instances that name nothing
    /// of its crate to the program, as it does with those of the built-ins.
    /// An edit of the library then compiles its own code only.
    pub defer_shared: bool,
}

/// One lowered object and the concrete definitions it expects other objects to supply.
pub struct LoweredCrate {
    pub module: Module,
    pub(crate) rust_entry: Option<String>,
    pub(crate) edited_symbol: Option<String>,
    pub required_instances: Vec<Instance>,
    /// The definitions of other objects that the collection followed, if they
    /// name nothing of the edited crates. All that they refer to is in an
    /// object of shared instances or in the dependencies' own.
    pub followed: Vec<String>,
    /// See [`LoweredCrate::repeated_instances`].
    repeated_instances: usize,
    pub call_hints: crate::slice_last::CallHints,
    pub(crate) library: Option<library_ir::LibraryLowering>,
    native_roots: Option<NativeRootPlan>,
    /// The summaries of a whole program that keeps them between builds.
    pub(crate) lazy: Option<lazy::Lazy>,
    /// Which definitions name the executable's crate, in an optimized whole
    /// program. The others are the same in every executable that uses them.
    pub(crate) own: Option<OwnDefinitions>,
}

/// The definitions of a whole program that name the executable's crate.
pub(crate) struct OwnDefinitions {
    /// For each function of an instance and the entry point, which come
    /// first in the module, whether it is one of them.
    pub(crate) functions: Vec<bool>,
    /// The statics of the executable's crate.
    pub(crate) statics: FxHashSet<String>,
    /// The other statics.
    pub(crate) shared_statics: FxHashSet<String>,
}

/// Roots and admitted instances from a successful native executable build.
pub struct NativeRootPlan {
    revisions: ([u8; 32], [u8; 32]),
    required: Vec<FunctionId>,
    roots: reachability::Roots,
    admitted: FxHashSet<Instance>,
    collection: Option<NativeCollection>,
}

struct NativeCollection {
    collected: std::sync::Arc<flux_mir::mono::Collected>,
    admitted: FxHashSet<Instance>,
}

/// An exact dependency and specialization revision plus a checked body edit
/// that preserves declarations, closure bodies, and all other MIR.
pub struct NativeRootReuse<'a> {
    pub revisions: ([u8; 32], [u8; 32]),
    /// A placement hint from a previous check, independent of code reuse.
    pub isolate: Option<FunctionId>,
    pub edit: Option<(&'a NativeRootPlan, FunctionId, &'a Body)>,
    pub code: Option<LibraryEdit>,
}

impl LoweredCrate {
    /// How many instances an unoptimized executable defines although they do
    /// not depend on its crate, because the linked objects lack them.
    pub fn repeated_instances(&self) -> usize {
        self.repeated_instances
    }

    pub fn has_native_roots(&self) -> bool {
        self.native_roots.is_some()
    }

    /// Identity of the checked function and its native calling convention.
    /// An instance's linkage name alone need not change with its signature.
    pub fn native_edit_bridge(&self) -> Option<(String, [u8; 32])> {
        let name = self.edited_symbol.as_ref()?;
        let f = self.module.functions.iter().find(|f| &f.name == name)?;
        if f.local || !f.hidden || f.weak_odr || f.attrs.weak {
            return None;
        }
        let (graph, payload) = self.native_roots.as_ref()?.revisions;
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(graph);
        hash.update(payload);
        hash.update(format!("{}{}", f.sig, f.attrs));
        Some((format!("_{name}"), hash.finalize().into()))
    }

    pub fn take_native_roots(&mut self) -> Option<NativeRootPlan> {
        self.native_roots.take()
    }
}

/// Lowers one object using stable crate identities and a fixed Rust convention.
///
/// `hir`, `typed` and `mir` must contain the checked source crate and its loaded
/// dependencies. Imported MIR is traversed to discover monomorphizations and
/// embedded-library requirements, while its non-generic definitions stay in the
/// owning object's code. Generic definitions use hidden, coalescible linkage.
///
/// This currently requires imported non-generic MIR as well as generic templates;
/// it does not read archives or infer missing dependency bodies from source.
///
/// # Errors
///
/// Returns diagnostics for invalid native signatures, monomorphization failures
/// and constant evaluation failures discovered while lowering concrete instances.
pub fn lower_crate(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
) -> Result<Module, Vec<Diagnostic>> {
    lower_crate_with_requirements(hir, typed, mir, compilation).map(|lowered| lowered.module)
}

/// Lowers an object and records its concrete dependencies before ownership filtering.
///
/// Persist `required_instances` with the owning object. Consumers add them to
/// [`Compilation::required_instances`] so embedded generic code needed only by
/// dependency objects is emitted with its original concrete arguments.
///
/// # Errors
///
/// Returns the same checking and lowering diagnostics as [`lower_crate`].
pub fn lower_crate_with_requirements(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            compilation: Some(compilation),
            ..LowerOptions::default()
        },
    )
}

/// Lowers an object using its requested IR optimization policy.
///
/// Full optimization can import small built-in bodies into separately compiled
/// libraries. Direct calls can inline the bodies while other references
/// continue to use the original definitions.
///
/// # Errors
/// Returns the same diagnostics as [`lower_crate_with_requirements`].
pub fn lower_with_optimization(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Option<Compilation<'_>>,
    optimization: crate::ObjectOptimization,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    let inline_small_builtins = matches!(
        optimization,
        crate::ObjectOptimization::Tier(crate::OptimizationTier::Full)
    ) && compilation
        .is_some_and(|c| matches!(c.kind, OutputKind::Library(_)));
    lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            compilation,
            timings,
            inline_small_builtins,
            optimization: Some(optimization),
            ..LowerOptions::default()
        },
    )
}

/// Validated inputs for reusing the native roots of a separately built library.
pub struct LibraryReachability<'a> {
    /// Path ordinals for shared, immutable dependency items.
    pub ordinals: Option<&'a DefinitionOrdinalPrefix>,
    /// The published interface, including the declarations, signatures, and
    /// checked constant and closure bodies.
    pub interface: [u8; 32],
    /// The exact ordered metadata checksums, including the built-in suite.
    pub dependencies: &'a [u8],
    /// The current process IDs behind the artifact's local indices.
    pub indices: &'a flux_hir::flib::CrateIndices,
    /// Retain the instances when the full collector inputs also match.
    pub reuse_collection: bool,
    /// Keep ownership of lowered code after split object emission.
    pub retain_code: bool,
}

/// Lowers a debug library with a cache of its native roots.
pub fn lower_with_library_roots(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    inputs: &LibraryReachability<'_>,
    edit: Option<LibraryEdit>,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            compilation: Some(compilation),
            timings,
            library_reachability: Some(inputs),
            native_ordinals: inputs.ordinals,
            library_edit: edit,
            optimization: Some(crate::ObjectOptimization::Tier(
                crate::OptimizationTier::None,
            )),
            ..LowerOptions::default()
        },
    )
}

/// Lowers a whole program whose symbols keep their names across source edits.
///
/// `identities` names every crate. It must not depend on crate contents.
///
/// # Errors
/// Returns the same diagnostics as [`lower_crate`].
///
/// With `reuse` and [`enable_reuse`], an unoptimized program copies the
/// instances whose inputs are unchanged since its last build in this process.
pub fn lower_program(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    identities: &[(flux_hir::CrateId, [u8; 32])],
    optimization: crate::ObjectOptimization,
    mut timings: Option<&mut LoweringTimings>,
    reuse: Option<&ProgramReuse<'_>>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    let lower = |timings: Option<&mut LoweringTimings>, fresh| {
        lower_inner(
            hir,
            typed,
            mir,
            LowerOptions {
                timings,
                program: Some(identities),
                optimization: Some(optimization),
                reuse,
                fresh,
                ..LowerOptions::default()
            },
        )
    };
    let lowered = lower(timings.as_deref_mut(), false)?;
    if lowered.lazy.as_ref().is_some_and(|lazy| lazy.stale) {
        // What the last build kept does not describe this program.
        return lower(timings, true);
    }
    Ok(lowered)
}

/// Lowers an optimized whole program that takes the instances it has in
/// common with the other programs of its build from the first one that lowers
/// them, while [`share_instances`] is in force. The result is the same as from
/// [`lower_program`].
///
/// # Errors
/// Returns the same diagnostics as [`lower_program`].
pub fn lower_shared_program(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    identities: &[(flux_hir::CrateId, [u8; 32])],
    optimization: crate::ObjectOptimization,
    timings: Option<&mut LoweringTimings>,
    shared: SharedLowering,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            timings,
            program: Some(identities),
            optimization: Some(optimization),
            shared: Some(shared),
            ..LowerOptions::default()
        },
    )
}

/// Lowers a fast-build program with edit-stable source symbols and the reified Rust ABI.
///
/// Source-owned definitions use query identities; imported and built-in symbols
/// retain artifact identities. These source objects must not be mixed with source
/// objects lowered through [`lower_crate`]. Unsupported query identities fall back
/// to artifact identities, so some edits can still invalidate unrelated units.
/// Runtime type IDs retain their existing artifact identity.
///
/// When no external object supplies definitions, generated instances have one
/// owner in this program and need no weak ODR sections. Ordinary weak symbols
/// retain their binding. Imported and built-in object contracts remain unchanged.
///
/// # Errors
/// Returns the same diagnostics as [`lower_crate_with_requirements`].
pub fn lower_partitioned_crate(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    let mut lowered = lower_inner(
        hir,
        typed,
        mir,
        LowerOptions {
            compilation: Some(compilation),
            timings,
            identity: SymbolIdentity::Query,
            ..LowerOptions::default()
        },
    )?;
    if matches!(compilation.kind, OutputKind::Executable)
        && compilation.imported.is_empty()
        && !compilation.builtin_object
    {
        for function in &mut lowered.module.functions {
            if function.weak_odr {
                function.weak_odr = false;
                function.attrs.noninterposable = function.hidden && !function.attrs.weak;
            }
        }
        for object in &mut lowered.module.data {
            object.weak_odr = false;
        }
        lowered.module.sync_function_attrs();
    }
    Ok(lowered)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SymbolIdentity {
    #[default]
    Artifact,
    Query,
}

struct LowerOptions<'a> {
    compilation: Option<Compilation<'a>>,
    timings: Option<&'a mut LoweringTimings>,
    target: Target,
    identity: SymbolIdentity,
    /// Edit-stable crate identities that name a whole program's symbols.
    program: Option<&'a [(flux_hir::CrateId, [u8; 32])]>,
    provided_symbols: Option<NativeDefinitions<'a>>,
    entry_only: Option<FunctionId>,
    native_ordinals: Option<&'a DefinitionOrdinalPrefix>,
    native_root_reuse: Option<NativeRootReuse<'a>>,
    inline_small_builtins: bool,
    optimization: Option<crate::ObjectOptimization>,
    reuse: Option<&'a ProgramReuse<'a>>,
    shared: Option<SharedLowering>,
    /// Lower every instance, whatever the last build kept.
    fresh: bool,
    /// Lower only these instances of a program whose instances are known.
    subset: Option<lazy::Subset<'a>>,
    library_reachability: Option<&'a LibraryReachability<'a>>,
    library_edit: Option<LibraryEdit>,
}

impl Default for LowerOptions<'_> {
    fn default() -> Self {
        Self {
            compilation: None,
            timings: None,
            target: default_target(),
            identity: SymbolIdentity::default(),
            program: None,
            provided_symbols: None,
            entry_only: None,
            native_ordinals: None,
            native_root_reuse: None,
            inline_small_builtins: false,
            optimization: None,
            reuse: None,
            shared: None,
            fresh: false,
            subset: None,
            library_reachability: None,
            library_edit: None,
        }
    }
}

/// Lowers a separately linked executable. The symbol set must come from the
/// exact checked dependency objects passed to the linker, whose native
/// requirements must be included in `compilation.required_instances`.
pub fn lower_linked_executable(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    symbols: &std::collections::HashSet<String>,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_with_native_definitions(
        hir,
        typed,
        mir,
        compilation,
        NativeDefinitions {
            dependencies: symbols,
            specializations: None,
            specialization_roots: None,
            shared: SharedDefinitions::Compile,
            edited: None,
            visit_native: false,
        },
        timings,
    )
}

/// Checked native inputs that accompany a separately lowered object.
pub struct NativeDefinitions<'a> {
    pub dependencies: &'a std::collections::HashSet<String>,
    pub specializations: Option<&'a std::collections::HashSet<String>>,
    /// Linker-visible roots for dependency specialization lowering.
    pub specialization_roots: Option<&'a std::collections::HashSet<String>>,
    pub shared: SharedDefinitions,
    /// Instances are shared if they name nothing of these crates. `None`
    /// stands for the crate being compiled.
    pub edited: Option<&'a [flux_hir::CrateId]>,
    /// The required instances are only those that a link asked for. Collection
    /// also has to find what the bodies of native definitions refer to.
    pub visit_native: bool,
}

/// What an object does with the instances that do not depend on the crates in
/// [`NativeDefinitions::edited`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SharedDefinitions {
    /// It compiles those that its native definitions lack.
    Compile,
    /// It leaves all of them to another object and lists them as requirements.
    Defer,
    /// `specializations` are the definitions of that other object, and the
    /// [`LoweredCrate::followed`] definitions from the build that made it.
    Kept,
}

/// Lowers a dependency closure or an executable that links compiled specializations.
pub fn lower_with_native_definitions(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    definitions: NativeDefinitions<'_>,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_native_object(
        hir,
        typed,
        mir,
        compilation,
        definitions,
        crate::ObjectOptimization::Tier(crate::OptimizationTier::None),
        timings,
    )
}

/// Lowers separately linked code with its selected optimization tier.
///
/// # Errors
/// Returns the same diagnostics as [`lower_crate_with_requirements`].
pub fn lower_native_object(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    definitions: NativeDefinitions<'_>,
    optimization: crate::ObjectOptimization,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    lower_native_object_with_ordinals(
        hir,
        typed,
        mir,
        compilation,
        (definitions, None, None),
        optimization,
        timings,
    )
}

/// Lowers separately linked code using the ordinals of shared dependency items.
///
/// # Errors
/// Returns the same diagnostics as [`lower_native_object`].
pub fn lower_native_object_with_ordinals(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    (definitions, prefix, native_root_reuse): (
        NativeDefinitions<'_>,
        Option<&DefinitionOrdinalPrefix>,
        Option<NativeRootReuse<'_>>,
    ),
    optimization: crate::ObjectOptimization,
    timings: Option<&mut LoweringTimings>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    let mut policy = LowerOptions {
        compilation: Some(compilation),
        timings,
        provided_symbols: Some(definitions),
        native_ordinals: prefix,
        optimization: Some(optimization),
        inline_small_builtins: matches!(
            optimization,
            crate::ObjectOptimization::Tier(crate::OptimizationTier::Full)
        ),
        ..LowerOptions::default()
    };
    if let Some(mut reuse) = native_root_reuse {
        policy.library_edit = reuse.code.take();
        policy.native_root_reuse = Some(reuse);
    }
    lower_inner(hir, typed, mir, policy)
}

/// Rebuilds only the isolated Rust entry unit. The caller must supply all
/// remaining definitions from a graph with the same non-entry inputs.
pub fn lower_native_entry(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    compilation: Compilation<'_>,
    entry: FunctionId,
    optimization: crate::ObjectOptimization,
    prefix: Option<&DefinitionOrdinalPrefix>,
) -> Option<crate::Module> {
    if !matches!(compilation.kind, OutputKind::Executable)
        || !matches!(
            optimization,
            crate::ObjectOptimization::CompactDebug
                | crate::ObjectOptimization::Tier(crate::OptimizationTier::None)
        )
    {
        return None;
    }
    let empty = std::collections::HashSet::new();
    let policy = LowerOptions {
        compilation: Some(compilation),
        entry_only: Some(entry),
        native_ordinals: prefix,
        provided_symbols: Some(NativeDefinitions {
            dependencies: &empty,
            specializations: Some(&empty),
            specialization_roots: None,
            shared: SharedDefinitions::Compile,
            edited: None,
            visit_native: false,
        }),
        optimization: Some(optimization),
        ..LowerOptions::default()
    };
    let lowered = lower_inner(hir, typed, mir, policy).ok()?;
    if !lowered.call_hints.last.is_empty() || !lowered.call_hints.unwrap.is_empty() {
        return None;
    }
    // Assembly and its unit would stay behind with the other units.
    if !crate::partition::can_split_module(&lowered.module) {
        return None;
    }
    // The C entry wrapper stays in its original object. Use the same
    // partition rules to copy literals and declare out-of-unit symbols.
    let partition = crate::Partition::with_separate_entry(
        &lowered,
        std::num::NonZeroUsize::new(2)?,
        crate::InlineCopies {
            instructions: 0,
            templates: false,
            depth: 64,
            spread: true,
        },
        "0",
    )?;
    partition
        .isolates_entry_of(&lowered)
        .then(|| partition.module(1))
}

fn lower_inner(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    options: LowerOptions<'_>,
) -> Result<LoweredCrate, Vec<Diagnostic>> {
    let LowerOptions {
        compilation,
        mut timings,
        target,
        identity,
        program,
        provided_symbols,
        entry_only,
        native_ordinals,
        native_root_reuse,
        inline_small_builtins,
        optimization,
        reuse,
        shared: shared_lowering,
        fresh,
        subset,
        library_reachability,
        mut library_edit,
    } = options;
    // Exceptional bodies cannot silently use abort-mode object emission.
    if mir.panic_strategy == flux_mir::PanicStrategy::Abort
        && let Some(body) = mir
            .bodies
            .iter()
            .map(|(_, body)| body)
            .chain(mir.closures.values())
            .chain(mir.consts.iter().map(|(_, body)| body))
            .find(|body| body.has_unwind())
    {
        let range = body
            .blocks
            .values()
            .find(|block| {
                block.terminator.unwind != flux_mir::UnwindAction::Unreachable
                    || matches!(
                        block.terminator.kind,
                        TerminatorKind::UnwindResume | TerminatorKind::UnwindTerminate
                    )
            })
            .expect("has_unwind found an exceptional terminator")
            .terminator
            .range;
        return Err(vec![Diagnostic::new(
            range,
            "exceptional MIR requires panic=unwind",
        )]);
    }
    let _shapes = shapes::scope(&typed.sigs);
    let _queries = flux_solve::remember_solver_queries(&hir.items, &typed.sigs);
    let _fields = flux_solve::remember_field_types(&typed.sigs);
    let _headers = flux_solve::remember_impl_headers(&hir.items, &typed.sigs);
    let start = timings.is_some().then(std::time::Instant::now);
    let monomorphic = |id: FunctionId| {
        let function = &hir.items.functions[id];
        let instance = Instance {
            function: id,
            args: &[],
        };
        (!generic_instance(&hir.items, instance)
            && !function.is_extern
            && mir.has_function_body(id))
        .then_some(instance)
    };
    let items = &hir.items;
    let stable_names = compilation.is_some() || program.is_some();
    let identities = program.unwrap_or_else(|| compilation.map_or(&[][..], |c| c.crate_hashes));
    let queries = (identity == SymbolIdentity::Query).then(|| {
        QuerySymbols::new(
            items,
            compilation.expect("query symbols require object ownership"),
        )
    });
    let debug_optimization = optimization.is_some_and(crate::ObjectOptimization::is_debug);
    let optimized = matches!(
        optimization,
        Some(crate::ObjectOptimization::Tier(
            crate::OptimizationTier::Full
        ))
    );
    let type_keys = mangle::TypeKeys::default();
    let naming = Naming {
        known_instances: None,
        type_keys: &type_keys,
        items,
        separate: stable_names,
        program: program.is_some(),
        queries: queries.as_ref(),
        query_all_instances: identity == SymbolIdentity::Query
            && compilation.is_some_and(|c| {
                matches!(c.kind, OutputKind::Executable)
                    && c.imported.is_empty()
                    && !c.builtin_object
            }),
    };
    let mut keys = DefinitionKeys::new(items, identities);
    if let Some(prefix) = native_ordinals {
        keys = keys.with_prefix(prefix);
    }
    let known_instances;
    let mut symbols = Symbols::new(naming, keys);
    let admitted = std::cell::RefCell::new(FxHashSet::default());
    let main_crate = [items.main_crate()];
    let shared_instances = |mode| {
        let provided = provided_symbols.as_ref()?;
        (provided.shared == mode)
            .then(|| shared::SharedInstances::new(items, provided.edited.unwrap_or(&main_crate)))
    };
    let shared = shared_instances(SharedDefinitions::Defer);
    let kept = shared_instances(SharedDefinitions::Kept);
    // What a library leaves to the executables that use it.
    let left_out = compilation
        .filter(|c| c.defer_shared && matches!(c.kind, OutputKind::Library(_)))
        .map(|_| shared::SharedInstances::new(items, &main_crate));
    // The admitted instances that an object of shared instances settles.
    let elsewhere = std::cell::RefCell::new(FxHashSet::default());
    // The object of the built-in functions keeps their statics to itself,
    // so a function that names one has to run there.
    let inline_library = debug_optimization && !compilation.is_some_and(|c| c.builtin_object);
    let leaf_inliner =
        (inline_library && (provided_symbols.is_some() || left_out.is_some())).then(|| {
            std::cell::RefCell::new(flux_mir::inline::InstanceInliner::new(
                hir,
                &typed.sigs,
                mir,
            ))
        });
    // Callers can get the body of a function that another object defines.
    let expand = |instance: Instance| {
        if let Some(inliner) = &leaf_inliner {
            return inliner.borrow_mut().may_inline(instance);
        }
        inline_small_builtins
            && match mir.function_body(items, &typed.sigs, instance.function) {
                // A deferred body may be loaded by another instance in
                // the same archive chunk before the inline copies are built.
                Ok(_) => {
                    mir.instance_body(items, &typed.sigs, instance)
                        .is_some_and(|(body, args)| {
                            small_import_body(items, &typed.sigs, instance, body, args, target)
                        })
                }
                // Let instance collection report the decode error.
                Err(_) => true,
            }
    };
    let native_leaf = |instance: Instance| {
        let Some(provided) = &provided_symbols else {
            return false;
        };
        if let Some(entry) = entry_only {
            if instance.function == entry {
                return false;
            }
            admitted.borrow_mut().insert(instance);
            return !expand(instance);
        }
        let function = &items.functions[instance.function];
        if admitted.borrow().contains(&instance) {
            return !expand(instance);
        }
        let owner = items.modules[function.loc.module].krate;
        let imported = compilation.is_some_and(|c| c.imported.contains(&owner));
        let cached = provided
            .specializations
            .filter(|_| !provided.edited.unwrap_or(&main_crate).contains(&owner));
        if !imported && cached.is_none() || instance.args.iter().any(|ty| ty.has_params()) {
            return false;
        }
        let generic = generic_instance(items, instance);
        let ordinary = imported
            && function.link_name.is_none()
            && !function.track_caller
            && (!instance.args.is_empty() || !generic);
        if !ordinary && cached.is_none() {
            return false;
        }
        let defined_natively = |name: &String| {
            let native = provided.dependencies.contains(name);
            if native && kept.is_some() && cached.is_some_and(|names| names.contains(name)) {
                elsewhere.borrow_mut().insert(instance);
            }
            native
        };
        let native = ordinary
            && if instance.args.is_empty() {
                defined_natively(&symbols.function(instance.function).name)
            } else {
                defined_natively(&instance_symbol(hir, &symbols, instance))
            };
        let held = !native
            && (cached.is_some_and(|names| {
                let name = instance_symbol(hir, &symbols, instance);
                let reified = (function.track_caller).then(|| format!("{name}.__flux_reify"));
                let defined = |names: &std::collections::HashSet<String>| {
                    names.contains(&name) && reified.as_ref().is_none_or(|it| names.contains(it))
                };
                match &kept {
                    // Unoptimized code gains nothing from a copy of its own.
                    // The object still compiles what it compiled in the
                    // build that made the other one, so that the same source
                    // gives the same program.
                    Some(kept) => {
                        defined(provided.dependencies)
                            || defined(names) && kept.can_define(instance)
                    }
                    None => defined(names),
                }
            }) || shared.as_ref().is_some_and(|shared| shared.admit(instance)));
        let present = native || held;
        if present {
            admitted.borrow_mut().insert(instance);
        }
        if held && provided.edited.is_some() {
            elsewhere.borrow_mut().insert(instance);
        }
        present && !expand(instance)
    };
    let native_leaf = provided_symbols
        .as_ref()
        .map(|_| &native_leaf as &dyn Fn(Instance) -> bool);
    let mut retained_functions = FxHashSet::default();
    let mut retained_statics = FxHashSet::default();
    let mut native_roots = None;
    let mut native_collection = None;
    let mut collection_key = None;
    let analysis_edit = library_edit
        .as_ref()
        .filter(|_| std::env::var_os("FLUX_EXPERIMENT_REUSE_LIBRARY_ANALYSIS").is_some());
    if let Some(c) = compilation {
        if matches!(c.kind, OutputKind::BuiltinSuite) {
            for (id, function) in hir
                .items
                .functions
                .iter()
                .take(hir.items.core.functions as usize)
            {
                if function.has_body && !function.is_extern && mir.bodies.get(id).is_none() {
                    let mut diagnostic =
                        Diagnostic::new(function.ret_range, "missing checked built-in MIR");
                    diagnostic.file = function.loc.file;
                    return Err(vec![diagnostic]);
                }
                if monomorphic(id).is_some() {
                    retained_functions.insert(id);
                }
            }
            for (id, konst) in hir.items.consts.iter().take(hir.items.core.consts as usize) {
                if konst.is_static.is_none() {
                    continue;
                }
                if konst.extern_symbol.is_none() && mir.const_values.items.get(id).is_none() {
                    let mut diagnostic =
                        Diagnostic::new(konst.def_range, "missing checked built-in static value");
                    diagnostic.file = konst.loc.file;
                    return Err(vec![diagnostic]);
                }
                retained_statics.insert(id);
            }
        } else if !matches!(c.kind, OutputKind::DependencySpecializations) {
            let mut imports = vec![false; items.crates.len()];
            for krate in c.imported {
                if let Some(imported) = imports.get_mut(krate.0 as usize) {
                    *imported = true;
                }
            }
            let imported = |function: FunctionId| {
                let owner = items.modules[items.functions[function].loc.module].krate;
                imports[owner.0 as usize]
            };
            // The imported provider also sees dead metadata bodies. Their user
            // definitions enter through export/template reachability below, rather
            // than becoming unconditional roots of the executable's source crate.
            let source_required: Vec<_> = c
                .required_functions
                .iter()
                .copied()
                .filter(|&id| !imported(id) && monomorphic(id).is_some())
                .collect();
            let own = match c.kind {
                OutputKind::Library(krate) => {
                    let find = || {
                        if c.defer_shared {
                            reachability::named::library(hir, mir, krate)
                        } else {
                            reachability::library(hir, &typed.sigs, mir, krate)
                        }
                    };
                    if let Some(inputs) = library_reachability {
                        let (roots, reused, key) = reachability::library_reusing(
                            mir,
                            inputs,
                            (c.defer_shared, inline_library),
                            analysis_edit,
                            timings.is_some(),
                            find,
                        );
                        if inputs.reuse_collection {
                            collection_key = key.map(|key| (key, inputs.indices));
                        }
                        if reused && timings.is_some() {
                            eprintln!("reused native library roots");
                        }
                        roots
                    } else {
                        find()
                    }
                }
                OutputKind::Executable => {
                    let reuse = native_root_reuse
                        .as_ref()
                        .filter(|_| provided_symbols.is_some() && !inline_small_builtins);
                    let checked = reuse.and_then(|reuse| {
                        let (prior, function, old) = reuse.edit?;
                        (prior.revisions == reuse.revisions
                            && prior.required == source_required
                            && reachability::same_body_effects(old, mir.bodies.get(function)?))
                        .then_some((prior, function, old))
                    });
                    let roots = if let Some((checked, function, old)) = checked {
                        if timings.is_some() {
                            eprintln!("reused executable native roots");
                        }
                        native_collection = checked.collection.as_ref().filter(|_| {
                            let encode = |body| {
                                let mut e = flux_hir::flib::Encoder::new();
                                e.positions = flux_hir::flib::Positions::Omitted;
                                flux_mir::mono::encode_collection_inputs(body, &typed.sigs, &mut e)
                                    .ok()?;
                                Some(e.into_bytes())
                            };
                            mir.bodies
                                .get(function)
                                .and_then(encode)
                                .zip(encode(old))
                                .is_some_and(|(current, old)| current == old)
                        });
                        admitted
                            .borrow_mut()
                            .extend(checked.admitted.iter().copied());
                        checked.roots.clone()
                    } else if entry_only.is_none() {
                        reachability::executable_statics(&hir.items)
                    } else {
                        // Another object holds what the entry does not reach.
                        reachability::executable(
                            hir,
                            &typed.sigs,
                            mir,
                            &source_required,
                            native_leaf,
                        )
                    };
                    if let Some(reuse) = reuse
                        && admitted.borrow().len() + roots.functions.len() + roots.statics.len()
                            <= 65_536
                    {
                        native_roots = Some(NativeRootPlan {
                            revisions: reuse.revisions,
                            required: source_required,
                            roots: roots.clone(),
                            admitted: admitted.borrow().clone(),
                            collection: None,
                        });
                    }
                    roots
                }
                OutputKind::BuiltinSuite | OutputKind::DependencySpecializations => unreachable!(),
            };
            retained_functions.extend(own.functions);
            retained_statics.extend(own.statics);
            if matches!(c.kind, OutputKind::Executable) {
                if provided_symbols.is_none() {
                    for &krate in c.imported {
                        let imported = reachability::library(hir, &typed.sigs, mir, krate);
                        retained_functions.extend(imported.functions);
                        retained_statics.extend(imported.statics);
                    }
                }
                // Embedded definitions still belong to the executable. Their
                // compiler-owned static roots retain the existing runtime policy.
                retained_statics.extend(hir.items.consts.iter().filter_map(|(id, c)| {
                    (id.index() < hir.items.core.consts as usize && c.is_static.is_some())
                        .then_some(id)
                }));
            }
            for &function in c.required_functions {
                if !imported(function) || retained_functions.contains(&function) {
                    retained_functions.insert(function);
                }
            }
        }
    }
    check_decoded(mir)?;
    let mut roots: Vec<_> = retained_functions
        .into_iter()
        .filter_map(monomorphic)
        .collect();
    let specialization_roots = provided_symbols
        .as_ref()
        .and_then(|definitions| definitions.specialization_roots);
    let visit_native = provided_symbols
        .as_ref()
        .is_some_and(|definitions| definitions.visit_native);
    let debug_specializations = (specialization_roots.is_some() || visit_native)
        && matches!(
            compilation.map(|c| c.kind),
            Some(OutputKind::DependencySpecializations)
        )
        && debug_optimization;
    if let Some(compilation) = compilation {
        if let Some(names) = specialization_roots {
            // Use the function's mangled path to skip unrelated instances
            // before computing their type keys. Exact names still decide
            // which specializations are emitted.
            let candidates: BTreeSet<_> = names
                .iter()
                .map(|name| name.strip_suffix(".__flux_reify").unwrap_or(name))
                .collect();
            // The names of the functions are cheaper still to compare.
            let parts: FxHashSet<_> = (candidates.iter())
                .flat_map(|name| mangle::segments(name).chain([*name]))
                .collect();
            roots.extend(
                compilation
                    .required_instances
                    .iter()
                    .copied()
                    .filter(|&instance| {
                        let function = &items.functions[instance.function];
                        let name = function.link_name.unwrap_or(function.name);
                        if !parts.contains(name.as_str()) {
                            return false;
                        }
                        let function = symbols.function(instance.function);
                        if !candidates.contains(function.name.as_str())
                            && function.instance_path().is_some_and(|path| {
                                candidates
                                    .range(path..)
                                    .next()
                                    .is_none_or(|name| !name.starts_with(path))
                            })
                        {
                            return false;
                        }
                        let name = instance_symbol(hir, &symbols, instance);
                        candidates.contains(name.as_str())
                    }),
            );
        } else {
            roots.extend_from_slice(compilation.required_instances);
        }
    }
    roots.sort_unstable_by_key(|i| i.function);
    let mut static_roots: Vec<_> = retained_statics.iter().copied().collect();
    static_roots.sort_unstable();
    let collection = if let (Some(timings), Some(start)) = (timings.as_deref_mut(), start) {
        let now = std::time::Instant::now();
        timings.roots = now.duration_since(start);
        Some(now)
    } else {
        None
    };
    let mut library_analysis = None;
    let leaves_out = |instance: Instance| {
        generic_instance(items, instance)
            && left_out.as_ref().is_some_and(|it| it.can_define(instance))
    };
    let library_leaf = |instance: Instance| leaves_out(instance) && !expand(instance);
    let library_leaf = left_out
        .as_ref()
        .map(|_| &library_leaf as &dyn Fn(Instance) -> bool);
    // Only whole programs name instances by stable crate identities alone,
    // and only unoptimized lowering reads no other function's body.
    let reuse = reuse.filter(|_| compilation.is_none() && program.is_some() && subset.is_none());
    let last = reuse
        .filter(|reuse| !fresh && !reuse.fresh)
        .and_then(|reuse| {
            let start = std::time::Instant::now();
            let last = reuse::last(reuse);
            if let Some(timings) = timings.as_deref_mut() {
                timings.summaries = start.elapsed();
            }
            last
        });
    let collected = match compilation.map(|c| c.kind) {
        _ if subset.is_some() => Ok(std::sync::Arc::clone(
            &subset.as_ref().expect("checked above").collected,
        )),
        Some(OutputKind::Library(_)) => {
            let workers = if roots.len() >= 256
                && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_MONO").is_some()
            {
                crate::workers::limit().get().min(4)
            } else {
                1
            };
            let collect = || {
                flux_mir::mono::collect_library(
                    hir,
                    &typed.sigs,
                    mir,
                    &roots,
                    &static_roots,
                    library_leaf,
                    workers,
                )
            };
            if let Some((reachability, indices)) = collection_key {
                library_collection::get(
                    hir,
                    &typed.sigs,
                    mir,
                    &library_collection::Inputs {
                        reachability: reachability.digest,
                        indices,
                        roots: &roots,
                        statics: &static_roots,
                        edit: analysis_edit,
                        timings: timings.is_some(),
                    },
                    collect,
                )
                .map(|result| {
                    library_analysis = result.key.map(|collection| library_ir::LibraryAnalysis {
                        reachability,
                        collection,
                        direct_requirements: None,
                    });
                    if timings.is_some() {
                        if result.reused {
                            eprintln!("reused library monomorphization");
                        } else if !result.collected.const_values.is_empty() {
                            eprintln!(
                                "library monomorphization evaluated {} constant instances",
                                result.collected.const_values.len()
                            );
                        }
                    }
                    result.collected
                })
            } else {
                collect().map(std::sync::Arc::new)
            }
        }
        Some(OutputKind::BuiltinSuite) => flux_mir::mono::collect_from_roots_and_statics(
            hir,
            &typed.sigs,
            mir,
            &roots,
            &static_roots,
        )
        .map(std::sync::Arc::new),
        Some(OutputKind::DependencySpecializations) => {
            let result = if (specialization_roots.is_some() || visit_native)
                && let Some(native_leaf) = native_leaf
            {
                // A native definition still refers to any specializations used
                // by its body. Record it as supplied, then let the collector
                // decode and visit its checked MIR. An object of shared
                // instances has those that its definitions use.
                let native_without_mir = |instance: Instance| {
                    native_leaf(instance)
                        && (!mir.has_function_body(instance.function)
                            || elsewhere.borrow().contains(&instance))
                };
                let workers = if debug_specializations {
                    crate::workers::limit().get().min(4)
                } else {
                    1
                };
                flux_mir::mono::collect_linked_roots_with_workers(
                    hir,
                    &typed.sigs,
                    mir,
                    &roots,
                    Some(&native_without_mir),
                    workers,
                )
            } else {
                flux_mir::mono::collect_linked_roots(hir, &typed.sigs, mir, &roots, native_leaf)
            };
            result.map(std::sync::Arc::new)
        }
        Some(OutputKind::Executable) if native_collection.is_some() => {
            let cached = native_collection.expect("matching executable instance collection");
            admitted.borrow_mut().clone_from(&cached.admitted);
            if timings.is_some() {
                eprintln!("reused executable monomorphization");
            }
            Ok(cached.collected.clone())
        }
        Some(OutputKind::Executable) => {
            let compact_specializations =
                matches!(optimization, Some(crate::ObjectOptimization::CompactDebug))
                    && provided_symbols
                        .as_ref()
                        .is_some_and(|defs| defs.specializations.is_some());
            let parallel_debug = matches!(
                optimization,
                None | Some(crate::ObjectOptimization::Tier(
                    crate::OptimizationTier::None
                ))
            ) && !inline_small_builtins
                && std::env::var_os("FLUX_EXPERIMENT_PARALLEL_LINKED_MONO").is_some();
            let workers = if compact_specializations || parallel_debug {
                crate::workers::limit().get().min(4)
            } else {
                1
            };
            if workers > 1 && timings.is_some() {
                eprintln!("linked monomorphization worker budget: {workers}");
            }
            flux_mir::mono::collect_linked_executable_with_workers(
                hir,
                &typed.sigs,
                mir,
                &roots,
                &static_roots,
                native_leaf,
                workers,
            )
            .map(std::sync::Arc::new)
        }
        None => {
            let workers = crate::workers::limit().get();
            let replay = reuse.map(|reuse| reuse::replay(reuse, last.as_ref()));
            let collect =
                |replay| flux_mir::mono::collect_program(hir, &typed.sigs, mir, workers, replay);
            let collected = collect(replay);
            if reuse.is_some_and(|reuse| reuse.verify)
                && last.is_some()
                && let (Ok(replayed), Ok(scanned)) = (&collected, &collect(None))
                && (replayed.instances != scanned.instances || replayed.reified != scanned.reified)
            {
                let message = "internal compiler error: the last build's instances are out of date";
                return Err(vec![Diagnostic::new(Default::default(), message)]);
            }
            collected.map(std::sync::Arc::new)
        }
    }
    .map_err(|d| vec![d])?;
    if let (Some(timings), Some(start)) = (timings.as_deref_mut(), collection) {
        timings.collect = start.elapsed();
        timings.scanned = (collected.replayed.as_ref())
            .map(|replayed| (replayed.scans(), collected.instances.len()));
    }
    let native_inputs_start = timings.as_ref().map(|_| std::time::Instant::now());
    let mut admitted = admitted.into_inner();
    if left_out.is_some() {
        // A reused collection asked nothing about its instances.
        admitted.extend((collected.instances.iter().copied()).filter(|&it| leaves_out(it)));
    }
    if let Some(roots) = &mut native_roots
        && collected.const_values.is_empty()
        && collected.instances.len() + collected.reified.len() + admitted.len() <= 65_536
    {
        roots.collection = Some(NativeCollection {
            collected: collected.clone(),
            admitted: admitted.clone(),
        });
    }
    if provided_symbols.is_some() && timings.is_some() {
        eprintln!(
            "native cutoff: {} verified dependency instances",
            admitted.len()
        );
    }
    let repeated_instances = kept.as_ref().map_or(0, |kept| {
        (collected.instances.iter())
            .filter(|&&instance| !admitted.contains(&instance) && kept.can_define(instance))
            .count()
    });
    let followed = provided_symbols
        .as_ref()
        .filter(|provided| {
            provided.shared != SharedDefinitions::Kept
                && (specialization_roots.is_some() || visit_native)
        })
        .and_then(|provided| provided.edited)
        .map(|edited| shared::SharedInstances::new(items, edited))
        // The next build would not look for an instance that only this
        // object has and that does not follow from the edited crates.
        .filter(|shared| {
            provided_symbols.as_ref().map(|it| it.shared) != Some(SharedDefinitions::Defer)
                || compilation.is_none_or(|compilation| {
                    !collected.instances.iter().any(|&instance| {
                        !admitted.contains(&instance)
                            && owns_instance(items, instance, compilation)
                            && shared.is_shared(instance)
                    })
                })
        })
        .map_or_else(Vec::new, |shared| {
            let elsewhere = elsewhere.borrow();
            let mut names: Vec<_> = (admitted.iter())
                .filter(|instance| {
                    !elsewhere.contains(instance)
                        && mir.has_function_body(instance.function)
                        && shared.can_define(**instance)
                })
                .map(|&instance| {
                    if instance.args.is_empty() {
                        symbols.function(instance.function).name.clone()
                    } else {
                        instance_symbol(hir, &symbols, instance)
                    }
                })
                .collect();
            names.sort_unstable();
            names
        });
    let retain_native = library_reachability.is_some_and(|library| library.retain_code)
        && provided_symbols.is_none()
        && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_NATIVE_REUSE").is_some();
    if retain_native
        && let Some(ordinals) = library_edit
            .as_mut()
            .and_then(|edit| edit.take_ordinals(&collected))
    {
        symbols.definitions.borrow_mut().reuse_ordinals(ordinals);
        if timings.is_some() {
            eprintln!("reused library definition ordinals");
        }
    }
    let instances = &collected.instances;
    let strong_symbols: FxHashSet<_> = instances
        .iter()
        .filter_map(|instance| {
            let function = &items.functions[instance.function];
            (!function.is_extern && !runtime_fallback(items, function))
                .then_some(function.link_name)
                .flatten()
        })
        .collect();
    let is_overridden = |function: &flux_hir::Function| {
        runtime_fallback(items, function)
            && function
                .link_name
                .is_some_and(|name| strong_symbols.contains(&name))
    };
    let requirements = || {
        compilation.map_or_else(Vec::new, |compilation| {
            instances
                .iter()
                .copied()
                .filter(|&instance| {
                    !owns_instance(&hir.items, instance, compilation)
                        || left_out.is_some() && admitted.contains(&instance)
                })
                .collect()
        })
    };
    let native_abi_start = timings.as_ref().map(|_| std::time::Instant::now());
    let edited_instances = library_edit
        .as_ref()
        .filter(|_| retain_native || native_roots.is_some())
        .and_then(|edit| edit.changed_function(&collected))
        .map(|function| {
            instances
                .iter()
                .copied()
                .filter(|instance| instance.function == function)
                .collect::<Vec<_>>()
        });
    if timings.is_some() && edited_instances.is_some() {
        eprintln!("rechecked C ABI call sites in the edited function");
    }
    // The last build checked the instances whose bodies are unchanged.
    let unchecked: Option<Vec<Instance>> = collected.replayed.as_ref().map(|replayed| {
        (instances.iter().zip(&replayed.known))
            .filter(|(_, known)| !**known)
            .map(|(&instance, _)| instance)
            .collect()
    });
    // The build that listed a subset's instances checked them.
    let errors = if subset.is_some() {
        Vec::new()
    } else {
        check_c_abi(
            hir,
            typed,
            mir,
            (edited_instances.as_deref())
                .or(unchecked.as_deref())
                .unwrap_or(instances),
            &admitted,
            target,
        )
    };
    if let (Some(timings), Some(start)) = (timings.as_deref_mut(), native_abi_start) {
        timings.native_abi = start.elapsed();
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut module = Module::default();
    module
        .assembly
        .extend(items.global_assembly.iter().filter_map(|(krate, text)| {
            let owns = compilation.is_none_or(|compilation| match compilation.kind {
                OutputKind::Executable => !compilation.imported.contains(krate),
                OutputKind::Library(owner) => *krate == owner,
                OutputKind::BuiltinSuite => {
                    let root = items.crates[krate.0 as usize].root;
                    items.is_core(root) || items.is_std(root)
                }
                OutputKind::DependencySpecializations => false,
            });
            owns.then(|| text.clone())
        }));
    let mut declared_abort = false;
    let mut declared: FxHashSet<_> = instances
        .iter()
        .filter(|&&instance| {
            let function = &items.functions[instance.function];
            !function.is_extern
                && function.link_name.is_some()
                && !function.is_naked
                && !is_overridden(function)
                && !admitted.contains(&instance)
                && compilation.is_none_or(|c| owns_instance(items, instance, c))
        })
        .map(|instance| symbols.function(instance.function).name.clone())
        .collect();
    let layouts = Layouts::new(items, &typed.sigs, &mir.discriminants);
    for (id, function) in hir.items.functions.iter() {
        // The same C function may be declared in several modules.
        if function.is_extern && declared.insert(symbols.function(id).name.clone()) {
            declared_abort |= function.name.as_str() == "abort";
            module.decls.push(FuncDecl {
                attrs: attrs(&typed.sigs[id], mir.panic_strategy, function.abi),
                name: symbols.function(id).name.clone(),
                sig: if function.abi.is_c() {
                    c_signature(
                        &typed.sigs,
                        &layouts,
                        &typed.sigs[id],
                        function.is_variadic,
                        target,
                    )
                } else {
                    signature(
                        &typed.sigs,
                        &layouts,
                        &typed.sigs[id],
                        function.is_variadic,
                        target,
                    )
                },
            });
        }
    }
    // Float remainder follows C fmod's truncation rule, including signed zero.
    for (name, scalar) in [("fmodf", Type::F32), ("fmod", Type::F64)] {
        if declared.insert(name.to_owned()) {
            module.decls.push(FuncDecl {
                name: name.into(),
                sig: Signature::new(&[scalar, scalar], &[scalar]),
                attrs: FunctionAttrs {
                    nounwind: true,
                    ..FunctionAttrs::default()
                },
            });
        }
    }
    // Each static's symbol, from its path as a function's is.
    let statics: FxHashMap<flux_hir::ConstId, String> = items
        .consts
        .iter()
        .filter(|(_, c)| c.is_static.is_some())
        .map(|(id, c)| {
            if let Some(symbol) = c.extern_symbol.or(c.export_symbol) {
                return (id, symbol.to_string());
            }
            let mut path = Vec::new();
            let mut m = Some(c.loc.module);
            while let Some(id) = m {
                path.push(items.modules[id].name.as_str());
                m = items.modules[id].parent;
            }
            path.reverse();
            path.push(c.name.map_or("_", |n| n.as_str()));
            let identity;
            if stable_names || id.index() >= items.core.consts as usize {
                identity = if stable_names {
                    if let Some(key) = symbols.naming.queries.and_then(|queries| {
                        queries.definition(items, flux_hir::flib::IdKind::Const, id.into_raw())
                    }) {
                        content_symbol("query_definition", key)
                    } else {
                        definition_symbol(
                            &mut symbols.definitions.borrow_mut(),
                            flux_hir::flib::IdKind::Const,
                            id.into_raw(),
                        )
                    }
                } else {
                    format!("__flux_s{}", id.index())
                };
                path.push(&identity);
            }
            (id, mangle(&path))
        })
        .collect();
    let names = |id: flux_hir::ConstId| items.const_name(id);
    let full = matches!(
        optimization,
        Some(crate::ObjectOptimization::Tier(
            crate::OptimizationTier::Full
        ))
    );
    let full_abort = full && mir.panic_strategy == flux_mir::PanicStrategy::Abort;
    let defer_inline_copies = inline_small_builtins;
    let last_and_unwrap = if full {
        items
            .lang_fns
            .get(&flux_intern::Symbol::intern("slice_last"))
            .copied()
            .zip(
                items
                    .lang_fns
                    .get(&flux_intern::Symbol::intern("option_unwrap"))
                    .copied(),
            )
            .filter(|&(last, unwrap)| {
                last.index() < items.core.functions as usize
                    && unwrap.index() < items.core.functions as usize
            })
    } else {
        None
    };
    let lang_fn = |name| {
        let name = flux_intern::Symbol::intern(name);
        items.lang_fns.get(&name).copied()
    };
    let external_signatures = module
        .decls
        .iter()
        .map(|decl| (decl.name.clone(), decl.sig.clone()))
        .collect();
    let inputs = Inputs {
        hir,
        typed,
        mir,
        target,
        compilation,
        last_and_unwrap,
        projected_pop: full_abort.then(|| lang_fn("vec_pop")).flatten(),
        direct_push: (full && is_aarch64(target))
            .then(|| lang_fn("vec_push"))
            .flatten(),
        // The scan lowering assumes that no call in the loop lands.
        specialize_string_scans: inline_small_builtins
            && mir.panic_strategy == flux_mir::PanicStrategy::Abort,
        defer_aggregate_copies: full_abort,
        defer_inline_copies,
        debug_optimization,
        inline_library,
        coalesce_builtins: debug_specializations,
        restrict_references: full,
        collected: &collected,
        external_signatures: &external_signatures,
        statics: &statics,
        retained_statics: &retained_statics,
    };
    let imported = |instance| {
        admitted.contains(&instance)
            || compilation.is_some_and(|c| !owns_instance(items, instance, c))
    };
    let retain_module = library_reachability.is_some_and(|inputs| {
        inputs.retain_code && collection_key.is_some() && collected.const_values.is_empty()
    }) || native_roots
        .as_ref()
        .is_some_and(|roots| roots.collection.is_some());
    let mut library = retain_module.then(|| library_ir::LibraryLowering {
        collection: std::sync::Arc::clone(&collected),
        edit: None,
        plan: None,
        ordinals: None,
        location_ends: FxHashMap::default(),
        analysis: library_analysis,
    });
    // Native admission already named most generic instances. All lowering
    // workers can borrow those names and keep only new lookups locally.
    if provided_symbols.is_some()
        && library_edit.is_none()
        && compilation.is_some_and(|c| matches!(c.kind, OutputKind::Executable))
        && !symbols.instances.borrow().is_empty()
    {
        known_instances = symbols.instances.take();
        symbols.naming.known_instances = Some(&known_instances);
    }
    let edited_symbol = native_root_reuse
        .as_ref()
        .and_then(|reuse| reuse.isolate)
        .filter(|&id| native_roots.is_some() && hir.bodies.get(id).is_some())
        .map(|id| symbols.function(id).name.clone());
    let replacement_start = timings.as_ref().map(|_| std::time::Instant::now());
    if let Some(edit) = library_edit
        && let Some(retained) = &mut library
        && let Some(replacement) = library_ir::replace(
            edit,
            &retained.collection,
            inputs,
            &symbols,
            &names,
            |instance| {
                let function = &items.functions[instance.function];
                instances.contains(&instance)
                    && !imported(instance)
                    && !is_overridden(function)
                    && !function.is_naked
            },
            retain_native,
        )
    {
        if let (Some(timings), Some(start), Some(end)) = (
            timings.as_deref_mut(),
            native_inputs_start,
            replacement_start,
        ) {
            timings.native_inputs = (end - start).saturating_sub(timings.native_abi);
        }
        if timings.is_some() {
            if native_roots.is_some() {
                eprintln!("reused the lowered executable after checking the edited function");
            } else {
                eprintln!("reused the lowered library after checking the edited function");
            }
        }
        retained.edit = replacement.edit;
        retained.location_ends = replacement.location_ends;
        let required_instances = if let Some(direct) = replacement.direct_requirements {
            let instances = direct.to_vec();
            if let Some(analysis) = &mut retained.analysis {
                analysis.direct_requirements = Some(direct);
            }
            instances
        } else {
            requirements()
        };
        if retain_native {
            retained.retain_ordinals(&symbols);
        }
        return Ok(LoweredCrate {
            module: replacement.module,
            rust_entry: None,
            edited_symbol,
            required_instances,
            followed: Vec::new(),
            repeated_instances: 0,
            call_hints: crate::CallHints::default(),
            library,
            native_roots,
            lazy: None,
            own: None,
        });
    }
    let mut ctx = Ctx::new(inputs, &symbols, &names);
    if let Some(inliner) = leaf_inliner {
        // It already knows the functions that the collection asked about.
        ctx.inliner = Some(inliner.into_inner());
    }
    ctx.pending_statics = if compilation.is_some() {
        static_roots
    } else {
        statics.keys().copied().collect()
    };
    if let Some(subset) = &subset {
        ctx.pending_statics.clear();
        let workers = crate::workers::limit().get();
        let naming = symbols.naming;
        (module.functions, _) = instances::lower(
            &mut ctx,
            inputs,
            naming,
            subset.instances,
            workers,
            false,
            None,
            None,
        );
        ctx.generated_functions.sort_by(|a, b| a.name.cmp(&b.name));
        ctx.generated_functions.dedup_by(|a, b| a.name == b.name);
        module.functions.append(&mut ctx.generated_functions);
        ctx.data
            .sort_by(|a, b| (&a.name, a.init.is_none()).cmp(&(&b.name, b.init.is_none())));
        ctx.data.dedup_by(|a, b| a.name == b.name);
        module.data = std::mem::take(&mut ctx.data);
        return Ok(LoweredCrate {
            module,
            rust_entry: None,
            edited_symbol: None,
            required_instances: Vec::new(),
            followed: Vec::new(),
            repeated_instances: 0,
            call_hints: crate::CallHints::default(),
            library: None,
            native_roots: None,
            lazy: None,
            own: None,
        });
    }
    let defer_imports = compilation.is_some_and(|c| matches!(c.kind, OutputKind::Library(_)));
    let mut inline_copies = Vec::new();
    let mut deferred_inline = Vec::new();
    let mut owned = Vec::new();
    // The node of each owned instance in the program's graph.
    let mut owned_nodes = Vec::new();
    for (index, &instance) in instances.iter().enumerate() {
        if is_overridden(&items.functions[instance.function]) {
            ctx.declare_instance(instance, &mut declared, &mut module.decls);
            continue;
        }
        if imported(instance) {
            if inline_small_builtins
                && let Some((body, args)) = mir.instance_body(items, &typed.sigs, instance)
                && (defer_inline_copies
                    || instance.args.is_empty()
                    || pointer_intrinsic_wrapper(items, body))
                && small_import_body(items, &typed.sigs, instance, body, args, target)
            {
                if defer_inline_copies {
                    deferred_inline.push(instance);
                } else {
                    inline_copies.push(build_inline_copy(&mut ctx, instance));
                }
            }
            if !defer_imports {
                ctx.declare_instance(instance, &mut declared, &mut module.decls);
            }
            continue;
        }
        if items.functions[instance.function].is_naked {
            mir.instance_body(items, &typed.sigs, instance);
            check_decoded(mir)?;
            let body = flux_mir::mono::body_of(hir, &typed.sigs, mir, instance);
            let assembly = ctx.naked_assembly(instance, &body)?;
            ctx.declare_instance(instance, &mut declared, &mut module.decls);
            module.assembly.push(assembly);
            continue;
        }
        owned.push(instance);
        if let Some(replayed) = &collected.replayed {
            owned_nodes.push(replayed.nodes[index]);
        }
    }
    if let (Some(timings), Some(start)) = (timings.as_deref_mut(), native_inputs_start) {
        timings.native_inputs = start.elapsed().saturating_sub(timings.native_abi);
    }
    // Without stable names, a symbol counts the instances named before it.
    let workers = if stable_names {
        crate::workers::limit().get()
    } else {
        1
    };
    let reuse = reuse.filter(|reuse| {
        owned.len() >= reuse.min_instances
            && !inputs.specialize_string_scans
            && !inputs.defer_aggregate_copies
            && !inputs.defer_inline_copies
            && inputs.last_and_unwrap.is_none()
            && inputs.projected_pop.is_none()
            && inputs.direct_push.is_none()
            && inputs.retained_statics.is_empty()
    });
    let session = reuse.map(|reuse| {
        // A callee's convention depends on whether it is reified anywhere.
        let reified = || {
            (collected.reified.iter())
                .map(|&instance| instance_symbol(hir, &symbols, instance))
                .collect()
        };
        reuse::Session::start(reuse, last.clone(), &collected, reified)
    });
    let shared_lowering = shared_lowering
        .filter(|_| program.is_some() && optimized && compilation.is_none())
        .and_then(|shared| {
            let (member, sources) = pool::join(shared.environment, items, main_crate[0], &owned)?;
            Some((shared.verify, member, sources))
        });
    // What this program lowers before it looks at the other ones.
    let claimed: Option<Vec<Instance>> = shared_lowering
        .as_ref()
        .filter(|(verify, ..)| !verify)
        .map(|(_, _, sources)| {
            (owned.iter().zip(sources))
                .filter(|(_, source)| source.is_none())
                .map(|(&instance, _)| instance)
                .collect()
        });
    let claimed = claimed.as_deref().unwrap_or(&owned);
    let records;
    (module.functions, records) = instances::lower(
        &mut ctx,
        inputs,
        symbols.naming,
        claimed,
        workers,
        shared_lowering.is_some(),
        timings.as_deref_mut(),
        (session.as_ref()).map(|(session, _)| (session, &owned_nodes[..])),
    );
    check_decoded(mir)?;
    if let Some((verify, member, sources)) = shared_lowering {
        let (idle, own) = (std::time::Duration::ZERO, main_crate[0]);
        let copies = if ctx.evaluator.failures.is_empty() && ctx.data_errors.is_empty() {
            crate::workers::with_idle_slots(idle, || {
                member.publish(|| pool::Pool::new(&ctx, own, claimed, &module.functions));
            });
            member.copies(&ctx, own, &owned, &sources)
        } else {
            // The program reports every error, as if it compiled alone.
            pool::Copies::none(owned.len())
        };
        drop(member);
        if timings.is_some() {
            eprintln!(
                "{} of {} instances lowered by other executables",
                copies.count(),
                owned.len()
            );
        }
        if verify {
            let differences = copies.differences(&ctx, &owned, &module.functions);
            assert!(
                differences.is_empty(),
                "other executables lowered {} definitions differently: {:?}",
                differences.len(),
                &differences[..differences.len().min(8)]
            );
        } else {
            let rest: Vec<Instance> = (0..owned.len())
                .filter(|&index| sources[index].is_some() && !copies.has(index))
                .map(|index| owned[index])
                .collect();
            let (rest, _) = instances::lower(
                &mut ctx,
                inputs,
                symbols.naming,
                &rest,
                workers,
                true,
                timings.as_deref_mut(),
                None,
            );
            let mut claimed = std::mem::take(&mut module.functions).into_iter();
            let mut rest = rest.into_iter();
            module.functions = crate::workers::with_idle_slots(idle, || {
                copies.take(&mut ctx, &owned, |index| match sources[index] {
                    None => claimed.next(),
                    Some(_) => rest.next(),
                })
            });
        }
    }
    let instance_functions = module.functions.len();
    let mut own = (program.is_some() && optimized).then(|| {
        let shared = shared::SharedInstances::new(items, &main_crate);
        let mut functions = Vec::with_capacity(instance_functions + 1);
        for &instance in &owned {
            let count = 1 + usize::from(ctx.has_pointer_wrapper(instance));
            functions.extend(std::iter::repeat_n(!shared.is_shared(instance), count));
        }
        let names = |own: bool| {
            (statics.iter())
                .filter(|&(&id, _)| {
                    let krate = items.modules[items.consts[id].loc.module].krate;
                    (krate == main_crate[0]) == own
                })
                .map(|(_, name)| name.clone())
                .collect()
        };
        OwnDefinitions {
            functions,
            statics: names(true),
            shared_statics: names(false),
        }
    });
    if !deferred_inline.is_empty() {
        inline_copies = used_inline_copies(&mut ctx, &module.functions, &deferred_inline);
    }
    // Constants whose values depend on generic arguments fail only
    // once code needs them, as in rustc.
    if !ctx.evaluator.failures.is_empty() {
        let mut errors: Vec<Diagnostic> = ctx
            .evaluator
            .failures
            .iter()
            .map(|(c, e)| {
                let mut d = Diagnostic::new(e.range, e.message.clone());
                d.file = items.consts[c.konst].loc.file;
                d
            })
            .collect();
        Diagnostic::sort(&mut errors);
        errors.dedup();
        return Err(errors);
    }
    // Every static, with its initial value, in memory a `static mut`
    // may write.
    let mut emitted_statics = FxHashSet::default();
    while let Some(id) = ctx.pending_statics.pop() {
        if !emitted_statics.insert(id)
            || items.consts[id].extern_symbol.is_some()
            || compilation.is_some_and(|c| !owns_static(items, id, c))
        {
            continue;
        }
        let symbol = &statics[&id];
        let item = &items.consts[id];
        let Some(value) = mir
            .const_values
            .get_checked(id, &[], items, &typed.sigs)
            .map_err(|error| {
                let mut diagnostic = Diagnostic::new(item.def_range, error.to_string());
                diagnostic.file = item.loc.file;
                vec![diagnostic]
            })?
        else {
            continue;
        };
        let ty = typed.sigs.consts[id];
        let (bytes, align) = ctx.value_bytes(value, ty);
        let exported = item.export_symbol.is_some();
        let section = link_section(item.link_section).unwrap_or_else(|message| {
            ctx.data_errors
                .push(Diagnostic::new(item.def_range, message));
            None
        });
        let data = DataObject {
            name: symbol.clone(),
            thread_local: false,
            local: compilation.is_none() && !exported,
            literal: false,
            weak_odr: false,
            weak: false,
            section,
            retain: exported,
            hidden: compilation.is_some() && !exported,
            init: Some(DataInit {
                constant: !items.consts[id].is_static_mut()
                    && !flux_solve::traits::has_interior_mutability(items, &typed.sigs, ty),
                align,
                items: bytes,
            }),
        };
        if exported
            && let Some(declaration) = ctx
                .data
                .iter_mut()
                .find(|d| d.name == *symbol && d.init.is_none())
        {
            *declaration = data;
        } else {
            ctx.data.push(data);
        }
    }
    if !ctx.data_errors.is_empty() {
        Diagnostic::sort(&mut ctx.data_errors);
        ctx.data_errors.dedup();
        return Err(ctx.data_errors);
    }
    let mut required_instances = match &shared {
        Some(shared) => shared.select(instances),
        None => requirements(),
    };
    if defer_imports {
        // The final collector follows calls inside the built-in templates.
        // Record a concrete built-in as a root only when this library's
        // functions or data name it. Assembly can also use an explicit link
        // name. Keep every non-builtin and argument-free requirement.
        let direct = library_reachability.is_some()
            && std::env::var_os("FLUX_EXPERIMENT_DIRECT_BUILTIN_ROOTS").is_some();
        let total = required_instances.len();
        required_instances.retain(|&instance| {
            let function = &items.functions[instance.function];
            if function.link_name.is_some() || symbols.instances.borrow().contains_key(&instance) {
                ctx.declare_instance(instance, &mut declared, &mut module.decls);
                return true;
            }
            !direct
                || instance.function.into_raw() >= items.core.functions
                || instance.args.is_empty()
        });
        if direct && required_instances.len() < total {
            if start.is_some() {
                eprintln!(
                    "library object requirements: {}/{total}",
                    required_instances.len()
                );
            }
            if let Some(analysis) = library.as_mut().and_then(|l| l.analysis.as_mut()) {
                analysis.direct_requirements = Some(required_instances.as_slice().into());
            }
        }
    }
    if ctx.uses_abort && !declared_abort {
        module.decls.push(abort_decl());
    }
    let mut rust_entry = None;
    if let Some((entry, id)) = build_entry_point(&mut ctx, &symbols, compilation) {
        if debug_optimization && provided_symbols.is_some() {
            rust_entry = Some(symbols.function(id).name.clone());
        }
        module.functions.push(entry);
        if let Some(own) = &mut own {
            own.functions.push(true);
        }
    }
    // Workers may have made the same object; a definition replaces declarations.
    ctx.data
        .sort_by(|a, b| (&a.name, a.init.is_none()).cmp(&(&b.name, b.init.is_none())));
    ctx.data.dedup_by(|a, b| a.name == b.name);
    if let Some(retained) = &mut library {
        retained.location_ends = library_ir::take_location_ends(&mut ctx);
    }
    ctx.generated_functions.sort_by(|a, b| a.name.cmp(&b.name));
    ctx.generated_functions.dedup_by(|a, b| a.name == b.name);
    let generated = std::mem::take(&mut ctx.generated_functions);
    let data = std::mem::take(&mut ctx.data);
    let assembly = std::time::Instant::now();
    let lazy = match session {
        Some((session, recorder)) => Some(lazy::assemble(
            &mut module,
            lazy::Lowered {
                instance_functions,
                generated,
                data,
                records,
                owned,
                nodes: owned_nodes,
                collected: std::sync::Arc::clone(&collected),
                statics: statics.values().cloned().collect(),
            },
            session.previous,
            recorder,
        )),
        None => {
            module.functions.extend(generated);
            module.data = data;
            None
        }
    };
    if let Some(timings) = timings {
        timings.assemble = assembly.elapsed();
    }
    if !inline_copies.is_empty() {
        redirect_small_import_calls(&mut module, inline_copies);
    }
    unwind::declare_personality(&mut module);
    // A program that keeps summaries hashes each function as it was
    // lowered: the units set the attributes of what they call, and their
    // keys cover those of every definition a unit refers to.
    if lazy.is_none() {
        sync_function_attrs(&mut module);
    }
    if !ctx.push_layouts.is_empty() {
        push_slots::forward_module(&mut module, &ctx.push_layouts);
    }
    check_decoded(mir)?;
    if retain_native && let Some(retained) = &mut library {
        retained.retain_ordinals(&symbols);
    }
    Ok(LoweredCrate {
        module,
        rust_entry,
        edited_symbol,
        required_instances,
        followed,
        repeated_instances,
        call_hints: ctx.call_hints,
        library,
        native_roots,
        lazy,
        own,
    })
}

/// The C library's `abort`, which lowered code calls where it must not return.
/// Reports a dependency's body that could not be decoded when it was first
/// needed.
fn check_decoded(mir: &FileMir) -> Result<(), Vec<Diagnostic>> {
    match mir.deferred_error() {
        Some(error) => Err(vec![Diagnostic::new(Default::default(), error.to_string())]),
        None => Ok(()),
    }
}

fn abort_decl() -> FuncDecl {
    FuncDecl {
        attrs: FunctionAttrs {
            noreturn: true,
            nounwind: true,
            ..FunctionAttrs::default()
        },
        name: "abort".to_owned(),
        sig: Signature::new(&[], &[]),
    }
}

/// [`Module::sync_function_attrs`] on the compile job's workers.
fn sync_function_attrs(module: &mut Module) {
    let attrs: FxHashMap<_, _> = module
        .decls
        .iter()
        .map(|decl| (decl.name.as_str(), &decl.attrs))
        .chain(module.functions.iter().map(|f| (f.name.as_str(), &f.attrs)))
        .collect();
    let updates = crate::partition::parallel(module.functions.len(), |index| {
        let changed = |(callee, decl): (FuncRef, &FuncDecl)| {
            let attrs = *attrs.get(decl.name.as_str())?;
            (decl.attrs != *attrs).then(|| (callee, attrs.clone()))
        };
        let callees = module.functions[index].callees();
        callees.filter_map(changed).collect::<Vec<_>>()
    });
    for (function, updates) in module.functions.iter_mut().zip(updates) {
        for (callee, attrs) in updates {
            function.set_callee_attrs(callee, attrs);
        }
    }
}

/// Where control goes from `block` when the blocks on the way do nothing but
/// jump on.
fn past_jumps(body: &Body, mut block: flux_mir::BasicBlock) -> flux_mir::BasicBlock {
    // Longer chains are rare, and empty loops never end.
    for _ in 0..8 {
        let data = &body.blocks[block];
        match data.terminator.kind {
            TerminatorKind::Goto(target) if data.statements.is_empty() => block = target,
            _ => break,
        }
    }
    block
}

/// The keel type of a scalar: an integer, `bool` or pointer.
fn keel_type(ty: Ty) -> Option<Type> {
    match ty.kind() {
        TyKind::Int(int) => Some(int_type(int)),
        TyKind::Float(flux_ty::FloatTy::F32) => Some(Type::F32),
        TyKind::Float(flux_ty::FloatTy::F64) => Some(Type::F64),
        TyKind::Bool => Some(Type::I8),
        TyKind::Char => Some(Type::I32),
        TyKind::RawPtr(..) | TyKind::Ref(..) | TyKind::FnPtr(_) => Some(Type::Ptr),
        // A function item has no value: it is its type.
        TyKind::FnDef(_) => None,
        TyKind::Tuple(_)
        | TyKind::Adt(..)
        | TyKind::Array(..)
        | TyKind::Slice(_)
        | TyKind::Str
        | TyKind::Dynamic(_)
        | TyKind::Closure(..)
        | TyKind::Param(_)
        | TyKind::Alias(_)
        | TyKind::Opaque(_)
        | TyKind::Never
        | TyKind::CStr
        | TyKind::Infer(_)
        | TyKind::Value(_)
        | TyKind::Error => None,
    }
}

/// The length of an array type, `len`: known once monomorphized.
fn array_len(len: Ty) -> u64 {
    len.as_usize()
        .expect("arrays' lengths are known once monomorphized")
}

/// The type of the discriminant of `ty`, an enum.
fn discriminant(sigs: &Signatures, ty: Ty) -> flux_ty::IntTy {
    sigs.discriminant_ty(ty).unwrap_or(flux_ty::IntTy::Isize)
}

/// The unsigned integer type of a tag `bytes` wide.
fn tag_int(bytes: u8) -> IntTy {
    match bytes {
        1 => IntTy::U8,
        2 => IntTy::U16,
        4 => IntTy::U32,
        8 => IntTy::U64,
        _ => IntTy::U128,
    }
}

/// Whether values of `ty` must stay in memory.
fn is_memory(sigs: &Signatures, ty: Ty) -> bool {
    shapes::is_memory(sigs, ty, is_memory_uncached)
}

fn is_memory_uncached(sigs: &Signatures, ty: Ty) -> bool {
    match ty.kind() {
        TyKind::Array(..) => true,
        TyKind::Adt(adt, _) if sigs.unions.contains(&adt.strukt) => true,
        // Arbitrary payload bytes, including an invalid enum tag, must
        // survive a move or return without a typed load and store.
        TyKind::Adt(adt, _) if sigs.builtins.maybe_uninit == Some(adt.strukt) => true,
        TyKind::Tuple(_) | TyKind::Adt(..) | TyKind::Closure(..) => {
            flux_solve::contents(sigs, ty)
                .is_some_and(|fields| fields.iter().any(|&f| is_memory(sigs, f)))
                || is_large_enum(sigs, ty)
        }
        _ => false,
    }
}

/// An enum with more leaves than this lives in memory. Held in variables,
/// an enum carries every variant's fields, and each copy, argument and
/// return moves all of them, though only one variant's mean anything.
/// In memory, a copy moves the bytes of the actual layout. A limit of 12
/// keeps small enums scalar and avoids passing all variants of generated
/// lexer results in separate slots.
const ENUM_MEMORY_LEAVES: usize = 12;

/// keel expands a `memmove` of up to this many bytes into loads and
/// stores itself, after inlining, and calls the C library's for more.
const KEEL_COPY_EXPAND_BYTES: u64 = 32;

/// Larger copies of values of memory types, up to this many bytes, are
/// loads and stores here rather than calls of `memmove`.
/// AArch64 can keep a 256-byte snapshot in sixteen vector registers.
fn copy_expand_bytes(target: Target) -> u64 {
    if is_aarch64(target) { 256 } else { 128 }
}

/// Whether `ty` is an enum of several variants with more than
/// [`ENUM_MEMORY_LEAVES`] leaves, its discriminant included.
fn is_large_enum(sigs: &Signatures, ty: Ty) -> bool {
    match flux_solve::variants(sigs, ty) {
        Some(variants) if variants.len() > 1 => {
            let fields: usize = variants
                .iter()
                .flat_map(|fields| fields.iter())
                .map(|&f| leaf_count(sigs, f))
                .sum();
            1 + fields > ENUM_MEMORY_LEAVES
        }
        _ => false,
    }
}

/// A pointer to a slice, `str` or trait object: its address, then its
/// length or vtable.
fn is_fat(sigs: &Signatures, ty: Ty) -> bool {
    matches!(ty.kind(), TyKind::Ref(_, p) | TyKind::RawPtr(_, p) if sigs.is_unsized(p))
}

/// A pointer to a trait object: its address, then its vtable's.
fn is_dyn_ptr(sigs: &Signatures, ty: Ty) -> bool {
    matches!(ty.kind(), TyKind::Ref(_, p) | TyKind::RawPtr(_, p) if sigs.metadata(p) == flux_ty::Metadata::VTable)
}

/// What a pointer or `Box` of type `ty` points to.
fn pointee_of(ty: Ty) -> Option<Ty> {
    match ty.kind() {
        TyKind::Ref(_, p) | TyKind::RawPtr(_, p) => Some(p),
        _ => flux_solve::box_pointee(ty),
    }
}

/// A `Box` of a trait object.
fn is_dyn_box(sigs: &Signatures, ty: Ty) -> bool {
    flux_solve::box_pointee(ty).is_some_and(|p| sigs.metadata(p) == flux_ty::Metadata::VTable)
}

/// The second leaf of a fat pointer: a length, or a vtable's address.
fn metadata_leaf(sigs: &Signatures, ty: Ty) -> Ty {
    if is_dyn_ptr(sigs, ty) {
        address_leaf()
    } else {
        Ty::int(IntTy::Usize)
    }
}

/// The leaf of a value of a memory type: the address of its bytes.
fn address_leaf() -> Ty {
    Ty::raw_ptr(Mutability::Not, Ty::UNIT)
}

/// The scalar leaves of a value of `ty`, in field order: none for `()`
/// and `!`, one for a scalar; an enum's discriminant, then every
/// variant's fields; the address of a value of a memory type; the
/// address and length of a pointer to a slice.
fn leaves(sigs: &Signatures, ty: Ty, out: &mut TypeLeaves) {
    shapes::leaves(sigs, ty, out, leaves_uncached);
}

fn leaves_uncached(sigs: &Signatures, ty: Ty, out: &mut TypeLeaves) {
    if is_memory(sigs, ty) {
        out.push(address_leaf());
        return;
    }
    if is_fat(sigs, ty) {
        out.push(address_leaf());
        out.push(metadata_leaf(sigs, ty));
        return;
    }
    if let Some(variants) = flux_solve::variants(sigs, ty) {
        if !variants.is_empty() {
            out.push(Ty::int(discriminant(sigs, ty)));
            out.extend(enum_leaves::share(sigs, &variants).1);
        }
        return;
    }
    match flux_solve::fields(sigs, ty) {
        Some(fields) => {
            for &field in fields {
                leaves(sigs, field, out);
            }
        }
        None if keel_type(ty).is_some() => out.push(ty),
        None => {}
    }
}

fn leaves_of(sigs: &Signatures, ty: Ty) -> TypeLeaves {
    let mut out = TypeLeaves::new();
    leaves(sigs, ty, &mut out);
    out
}

fn leaf_count(sigs: &Signatures, ty: Ty) -> usize {
    shapes::leaf_count(sigs, ty, leaf_count_uncached)
}

fn leaf_count_uncached(sigs: &Signatures, ty: Ty) -> usize {
    if is_memory(sigs, ty) {
        return 1;
    }
    if is_fat(sigs, ty) {
        return 2;
    }
    if flux_solve::variants(sigs, ty).is_some() {
        return leaves_of(sigs, ty).len();
    }
    match flux_solve::fields(sigs, ty) {
        Some(fields) => fields.iter().map(|&f| leaf_count(sigs, f)).sum(),
        None => usize::from(keel_type(ty).is_some()),
    }
}

/// The first leaf of variant `variant` among those of `ty`, an enum.
fn variant_start(sigs: &Signatures, ty: Ty, variant: u32) -> usize {
    let starts = |sigs: &Signatures, ty: Ty| {
        let variants = flux_solve::variants(sigs, ty).expect("variants are of enums");
        enum_leaves::share(sigs, &variants).0
    };
    1 + shapes::variant_start(sigs, ty, variant, starts)
}

/// A keel layout of `size` bytes aligned to `align`, for an `sret`
/// pointer to a value of a memory type: keel needs only its bytes.
fn bytes_layout(size: u64, align: u64) -> Layout {
    for scalar in [Type::I64, Type::I32, Type::I16] {
        let bytes = Layout::Scalar(scalar).size();
        if align >= bytes && size.is_multiple_of(bytes) {
            return Layout::Array(Box::new(Layout::Scalar(scalar)), (size / bytes) as u32);
        }
    }
    Layout::Array(Box::new(Layout::Scalar(Type::I8)), size as u32)
}

/// The fields of a value of `place`'s type: of the variant it was
/// downcast to, or its own.
fn place_fields(sigs: &Signatures, place: PlaceTy) -> &'static [Ty] {
    flux_solve::variant_fields(sigs, place.ty, place.variant.unwrap_or(0))
        .expect("fields are of aggregates")
}

/// Where a place's value is.
#[derive(Clone, Copy)]
enum Location {
    /// Leaves `start..start + len` of a local held in variables.
    Vars {
        local: Local,
        start: usize,
        len: usize,
    },
    /// In memory, at an address.
    Memory(Value),
}

fn int_type(int: IntTy) -> Type {
    match int.bits() {
        8 => Type::I8,
        16 => Type::I16,
        32 => Type::I32,
        64 => Type::I64,
        _ => Type::I128,
    }
}

/// The width of an integer, `char` or `bool` value.
fn bits(ty: Ty) -> u32 {
    match ty.kind() {
        TyKind::Char => 32,
        _ => ty.as_int().map_or(8, IntTy::bits),
    }
}

/// What lowering every instance reads.
#[derive(Clone, Copy)]
struct Inputs<'a> {
    hir: &'a Hir,
    typed: &'a TypedFile,
    mir: &'a FileMir,
    target: Target,
    compilation: Option<Compilation<'a>>,
    last_and_unwrap: Option<(FunctionId, FunctionId)>,
    projected_pop: Option<FunctionId>,
    direct_push: Option<FunctionId>,
    specialize_string_scans: bool,
    defer_aggregate_copies: bool,
    defer_inline_copies: bool,
    debug_optimization: bool,
    inline_library: bool,
    coalesce_builtins: bool,
    restrict_references: bool,
    collected: &'a flux_mir::mono::Collected,
    external_signatures: &'a FxHashMap<String, Signature>,
    statics: &'a FxHashMap<flux_hir::ConstId, String>,
    retained_statics: &'a FxHashSet<flux_hir::ConstId>,
}

struct Ctx<'a> {
    /// The object is for a debug build, so keel runs few passes or none.
    debug_optimization: bool,
    /// Writes comparisons so that keel needs no branches, in release builds.
    comparisons: Option<flux_mir::inline::InstanceInliner<'a>>,
    /// Inlines small library functions, in debug builds.
    inliner: Option<flux_mir::inline::InstanceInliner<'a>>,
    last_and_unwrap: Option<(FunctionId, FunctionId)>,
    call_hints: crate::slice_last::CallHints,
    inline_refs: Option<FxHashMap<String, Instance>>,
    projected_pop: Option<FunctionId>,
    pop_slot_helpers: FxHashMap<Instance, String>,
    direct_push: Option<FunctionId>,
    push_layouts: FxHashMap<String, push_slots::VecLayout>,
    checked_pushes: FxHashSet<Instance>,
    target: Target,
    panic_strategy: flux_mir::PanicStrategy,
    mir: &'a FileMir,
    specialize_string_scans: bool,
    defer_aggregate_copies: bool,
    coalesce_builtins: bool,
    restrict_references: bool,
    indirect_thunks: FxHashMap<(Signature, Vec<Type>), String>,
    generated_functions: Vec<Function>,
    /// Reuse SSA construction tables across functions without retaining their state.
    builder_context: FunctionBuilderContext,
    hir: &'a Hir,
    typed: &'a TypedFile,
    compilation: Option<Compilation<'a>>,
    retained_statics: FxHashSet<flux_hir::ConstId>,
    pending_statics: Vec<flux_hir::ConstId>,
    /// The values of constants that code without generic parameters
    /// names.
    const_values: &'a flux_mir::eval::ConstValues,
    /// The discriminants of enums that are not literals'.
    discriminants: &'a flux_mir::Discriminants,
    /// Evaluates the others, for the instances that use them.
    evaluator: flux_mir::eval::Evaluator<'a>,
    instance_values: FxHashMap<flux_ty::ConstInstance, flux_mir::eval::Value>,
    /// The instances of the program and the constants they were found to use.
    collected: &'a flux_mir::mono::Collected,
    /// Trait selection and argument normalization are fixed during lowering.
    resolved_instances: FxHashMap<Instance, Instance>,
    /// How the leaves of each enum lie in memory.
    enum_plans: FxHashMap<Ty, Rc<enum_leaves::Plan>>,
    /// Normalization reads the fixed items and signatures of this lowering.
    normalized_signatures: FxHashMap<Instance, FnSig>,
    /// The reference types found to be, or not to be, the only way to what
    /// they refer to while a function that takes them runs.
    exclusive_references: FxHashMap<Ty, bool>,
    symbols: &'a Symbols<'a>,
    /// The data object of each static.
    statics: &'a FxHashMap<flux_hir::ConstId, String>,
    uses_abort: bool,
    /// The data object of each `Location` a `#[track_caller]` function
    /// is passed, by file and offset.
    locations: FxHashMap<(flux_hir::FileId, u32), String>,
    /// The last location materialized in each file on completed workers.
    location_ends: FxHashMap<flux_hir::FileId, u32>,
    /// The data object holding each distinct C string, by its bytes.
    strings: FxHashMap<Box<[u8]>, String>,
    /// The vtable of each type as each trait object: `(object, type)`.
    vtables: FxHashMap<(Ty, Ty), String>,
    /// The data objects of promoted constants, by their bytes and
    /// alignment.
    promoted: FxHashMap<(Vec<u8>, u32), String>,
    /// Allocation identity is only a process-local shortcut before content hashing.
    referenced_storage: FxHashMap<(usize, Ty), ReferencedStorage>,
    /// Monomorphic constant addresses also form DAG edges by item identity.
    named_constants: FxHashMap<flux_hir::ConstId, String>,
    data: Vec<DataObject>,
    data_errors: Vec<Diagnostic>,
    // Keel requires a single declared signature for each native symbol. Calls
    // through other source declarations retain their own typed indirect ABI.
    external_signatures: &'a FxHashMap<String, Signature>,
    /// How values are laid out in memory, as rustc lays them out.
    layouts: Layouts<'a>,
}

impl<'a> Ctx<'a> {
    fn new(
        inputs: Inputs<'a>,
        symbols: &'a Symbols<'a>,
        names: &'a dyn Fn(flux_hir::ConstId) -> String,
    ) -> Self {
        let Inputs {
            hir, typed, mir, ..
        } = inputs;
        Ctx {
            debug_optimization: inputs.debug_optimization,
            comparisons: (!inputs.debug_optimization)
                .then(|| flux_mir::inline::InstanceInliner::for_comparisons(hir, &typed.sigs, mir)),
            inliner: inputs
                .inline_library
                .then(|| flux_mir::inline::InstanceInliner::new(hir, &typed.sigs, mir)),
            last_and_unwrap: inputs.last_and_unwrap,
            call_hints: crate::slice_last::CallHints::default(),
            inline_refs: inputs.defer_inline_copies.then(FxHashMap::default),
            projected_pop: inputs.projected_pop,
            pop_slot_helpers: FxHashMap::default(),
            direct_push: inputs.direct_push,
            push_layouts: FxHashMap::default(),
            checked_pushes: FxHashSet::default(),
            target: inputs.target,
            panic_strategy: mir.panic_strategy,
            mir,
            specialize_string_scans: inputs.specialize_string_scans,
            defer_aggregate_copies: inputs.defer_aggregate_copies,
            coalesce_builtins: inputs.coalesce_builtins,
            restrict_references: inputs.restrict_references,
            indirect_thunks: FxHashMap::default(),
            generated_functions: Vec::new(),
            builder_context: FunctionBuilderContext::new(),
            hir,
            typed,
            compilation: inputs.compilation,
            retained_statics: inputs.retained_statics.clone(),
            pending_statics: Vec::new(),
            const_values: &mir.const_values,
            discriminants: &mir.discriminants,
            evaluator: flux_mir::eval::Evaluator::new(
                &hir.items,
                &typed.sigs,
                &mir.bodies,
                &mir.consts,
                names,
            )
            .with_file_mir(mir),
            instance_values: FxHashMap::default(),
            collected: inputs.collected,
            resolved_instances: FxHashMap::default(),
            enum_plans: FxHashMap::default(),
            normalized_signatures: FxHashMap::default(),
            exclusive_references: FxHashMap::default(),
            symbols,
            statics: inputs.statics,
            uses_abort: false,
            locations: FxHashMap::default(),
            location_ends: FxHashMap::default(),
            strings: FxHashMap::default(),
            vtables: FxHashMap::default(),
            promoted: FxHashMap::default(),
            referenced_storage: FxHashMap::default(),
            named_constants: FxHashMap::default(),
            data: Vec::new(),
            data_errors: Vec::new(),
            external_signatures: inputs.external_signatures,
            layouts: Layouts::new(&hir.items, &typed.sigs, &mir.discriminants),
        }
    }

    /// `body`, of `instance`, with small library functions inlined in
    /// objects keel does not optimize.
    fn inline_small<'b>(
        &mut self,
        instance: Instance,
        body: std::borrow::Cow<'b, Body>,
    ) -> std::borrow::Cow<'b, Body> {
        let Some(mut inliner) = self.inliner.take() else {
            return body;
        };
        let body = inliner.inline(instance, body, &mut |callee| self.resolve_instance(callee));
        self.inliner = Some(inliner);
        body
    }

    /// `body`, of `instance`, without branches and calls if it is a
    /// comparison and the build asks for speed.
    fn flat_comparison<'b>(
        &mut self,
        instance: Instance,
        body: std::borrow::Cow<'b, Body>,
    ) -> std::borrow::Cow<'b, Body> {
        let Some(mut comparisons) = self.comparisons.take() else {
            return body;
        };
        let body =
            comparisons.comparison(instance, body, &mut |callee| self.resolve_instance(callee));
        self.comparisons = Some(comparisons);
        body
    }

    /// Whether `func` is the library's `memcmp`, as an operation that keel
    /// knows: comparing a few bytes then needs no call.
    fn compares_bytes(&self, func: FunctionId) -> bool {
        let items = &self.hir.items;
        let function = &items.functions[func];
        function.is_extern
            && func.index() < items.core.functions as usize
            && function.name.as_str() == "memcmp"
            && !self.debug_optimization
            && self.target != Target::Wasm32UnknownUnknown
    }

    fn resolve_instance(&mut self, instance: Instance) -> Instance {
        if instance.args.is_empty()
            && !matches!(
                self.hir.items.functions[instance.function].owner,
                Some(Owner::Trait(_))
            )
        {
            return instance;
        }
        *self.resolved_instances.entry(instance).or_insert_with(|| {
            flux_solve::traits::resolve_instance(&self.hir.items, &self.typed.sigs, instance)
        })
    }

    fn normalized_signature(&mut self, instance: Instance) -> FnSig {
        self.normalized_signatures
            .entry(instance)
            .or_insert_with(|| {
                flux_solve::traits::instance_sig(
                    &self.hir.items,
                    &self.typed.sigs,
                    instance.function,
                    instance.args,
                )
            })
            .clone()
    }

    /// The discriminant of variant `variant` of enum `strukt`, as bits.
    fn discriminant(&mut self, strukt: flux_hir::StructId, variant: u32) -> u128 {
        let items = &self.hir.items;
        flux_mir::discriminant_bits(items, self.discriminants, strukt, variant)
            .or_else(|| self.evaluator.discriminant(strukt, variant).ok())
            .expect("discriminants are evaluated before code generation")
    }

    /// `instance`, whose MIR is `body` with its generic arguments
    /// substituted.
    fn function(&mut self, instance: Instance, body: &Body, pointer_wrapper: bool) -> Function {
        let sig = &self.normalized_signature(instance);
        let takes_location = !pointer_wrapper && self.takes_location(instance);
        let signature = self.instance_signature(instance, sig, pointer_wrapper);
        let mut function = Function::new(
            if pointer_wrapper {
                self.pointer_symbol(instance)
            } else {
                instance_symbol(self.hir, self.symbols, instance)
            },
            signature,
        );
        if self.restrict_references {
            function.restrict_params = self.restricted_params(instance, sig);
        }
        function.local = self.compilation.is_none()
            && self.hir.items.functions[instance.function]
                .link_name
                .is_none();
        function.attrs = attrs(
            sig,
            self.panic_strategy,
            self.hir.items.functions[instance.function].abi,
        );
        if !pointer_wrapper {
            let data = &self.hir.items.functions[instance.function];
            function.attrs.section = link_section(data.link_section).unwrap_or_else(|message| {
                self.data_errors
                    .push(Diagnostic::new(data.def_range, message));
                None
            });
            match data.inline {
                Some(flux_hir::InlineHint::Hint) => function.attrs.inlinehint = true,
                Some(flux_hir::InlineHint::Always) => function.attrs.alwaysinline = true,
                Some(flux_hir::InlineHint::Never) => function.attrs.noinline = true,
                // A panic path: expanding it only grows its callers, and out
                // of line it doesn't make them look recursive.
                None => function.attrs.noinline = function.attrs.noreturn,
            }
            function.attrs.cold = data.cold;
        }
        if is_x86_64(self.target) {
            let owner = body.owner.unwrap_or(instance.function);
            let data = &self.hir.items.functions[owner];
            let features = data.target_features.as_deref().unwrap_or(&[]);
            // These `core::arch` functions require the caller to check CPUID.
            // Their Rust signatures do not require a target-feature attribute for the instruction.
            let instruction_feature = if self.hir.items.is_core(data.loc.module) {
                match data.name.as_str() {
                    "_mm_clflush" => Some("clflush"),
                    "__rdtscp" => Some("rdtscp"),
                    _ => None,
                }
            } else {
                None
            };
            let fused_multiply = features
                .iter()
                .any(|feature| feature.as_str().starts_with("avx512"))
                .then(|| "fma".to_owned());
            function.attrs.target_features = keel_ir::X86TargetFeatures::new(
                features
                    .iter()
                    .filter_map(|feature| match feature.as_str() {
                        "sse" | "sse2" => None, // Part of Keel's x86-64 baseline.
                        "sse4.1" => Some("sse41".to_owned()),
                        "sse4.2" => Some("sse42".to_owned()),
                        "sse4a" => Some("sse3".to_owned()),
                        "cmpxchg16b" => Some("cx16".to_owned()),
                        // The backend models these prerequisite sets. The library
                        // encodes additional instructions in feature-guarded assembly.
                        "avx512bf16" | "avx512bitalg" | "avx512fp16" | "avx512vbmi"
                        | "avx512vbmi2" => Some("avx512bw".to_owned()),
                        "avx512ifma" | "avx512vnni" | "avx512vpopcntdq" => {
                            Some("avx512f".to_owned())
                        }
                        "avxifma" | "avxneconvert" | "avxvnni" | "avxvnniint8" | "avxvnniint16" => {
                            Some("avx2".to_owned())
                        }
                        "sha512" | "sm4" => Some("avx2".to_owned()),
                        "sm3" => Some("avx".to_owned()),
                        "xsavec" | "xsaveopt" | "xsaves" => Some("xsave".to_owned()),
                        "fxsr" | "gfni" | "kl" | "tbm" | "widekl" => None,
                        feature => Some(feature.to_owned()),
                    })
                    .chain(instruction_feature.map(str::to_owned))
                    .chain(fused_multiply),
            )
            .expect("validated x86 target features");
        }
        let fallback = runtime_fallback(
            &self.hir.items,
            &self.hir.items.functions[instance.function],
        );
        // The executable and its demand-compiled dependency instances can
        // both reach the same embedded Rust body. Let the executable's copy
        // prevail, including for a track_caller function's pointer wrapper.
        let shared_builtin = self.coalesce_builtins
            && instance.function.into_raw() < self.hir.items.core.functions
            && self.hir.items.functions[instance.function]
                .link_name
                .is_none();
        function.weak_odr = fallback
            || shared_builtin
            || self.compilation.is_some() && generic_instance(&self.hir.items, instance);
        // Separate instances coalesce inside the executable and cannot be
        // interposed by another image. Hidden binding permits direct addresses.
        function.hidden = self.compilation.is_some() && !fallback;
        // Hidden strong definitions bind within this executable, so the
        // optimizer may substitute their bodies at direct calls. The linker may
        // keep another object's copy of a weak ODR instance instead, so those
        // promise only that every copy has an equivalent body.
        function.attrs.noninterposable = function.hidden && !function.weak_odr;
        function.attrs.no_semantic_interposition = function.hidden && function.weak_odr;
        let typed = self.typed;
        let owner = body.owner.unwrap_or(instance.function);
        let file = self.hir.items.functions[owner].loc.file;
        let convention = self.convention(instance);
        // A call through a pointer is located at the function's definition.
        let definition = pointer_wrapper.then(|| {
            let data = &self.hir.items.functions[instance.function];
            self.location(data.loc.file, data.def_range.start())
        });
        let builder_context = std::mem::take(&mut self.builder_context);
        let lower = Lower {
            ctx: self,
            sigs: &typed.sigs,
            body,
            file,
            convention,
            takes_location,
            definition,
            caller_location: None,
            b: FunctionBuilder::with_context(&mut function, builder_context),
            blocks: Vec::new(),
            vars: Vec::new(),
            scan_activity: None,
            variable_lists: SlicePool::default(),
            slots: Vec::new(),
            sret: None,
            direct_sret: Vec::new(),
            return_slot_unborrowed: false,
            placed: Vec::new(),
            uninit: Vec::new(),
            callees: FxHashMap::default(),
            address_align: FxHashMap::default(),
            panic_block: None,
            unwind_action: flux_mir::UnwindAction::Unreachable,
            exception_slot: None,
            landing_blocks: FxHashMap::default(),
            cleanup_propagates: None,
            cleanups: None,
        };
        self.builder_context = lower.body();
        if body.has_unwind() {
            // Cleanup that no call enters was lowered to traps.
            crate::nounwind::remove_unreachable_blocks(&mut function);
        }
        // Only a frame with a landing pad needs the personality, and some of
        // keel's passes leave out a function that has one.
        if function.layout_insts().any(|(_, inst)| {
            matches!(
                function.inst_data(inst),
                keel_ir::InstData::LandingPad { .. }
            )
        }) {
            function.personality = Some(unwind::PERSONALITY.into());
        }
        if let Some(push) = self.direct_push {
            push_slots::record_calls(self, push, body);
        }
        if let Some(pop) = self.projected_pop {
            popped_payload::forward(self, pop, body, &mut function);
        }
        if let Some(ty) = self.layouts.take_unknown() {
            let data = &self.hir.items.functions[owner];
            let message = format!("the layout of `{ty}` is not known");
            let mut error = Diagnostic::new(data.def_range, message);
            error.file = file;
            self.data_errors.push(error);
        }
        function
    }

    fn convention(&self, instance: Instance) -> Convention {
        let function = &self.hir.items.functions[instance.function];
        if function.abi.is_c() {
            Convention::C
        } else if function.is_extern
            || function.link_name.is_some()
            || self.compilation.is_some()
            || self.collected.reified.contains(&instance)
        {
            // Imported and exported Rust symbols use the same convention as
            // Rust function pointers and separately compiled Rust functions.
            Convention::RustReified
        } else {
            Convention::RustFast
        }
    }

    fn declare_instance(
        &self,
        instance: Instance,
        declared: &mut FxHashSet<String>,
        declarations: &mut Vec<FuncDecl>,
    ) {
        let items = &self.hir.items;
        let sig = flux_solve::traits::instance_sig(
            items,
            &self.typed.sigs,
            instance.function,
            instance.args,
        );
        let function = &items.functions[instance.function];
        let name = instance_symbol(self.hir, self.symbols, instance);
        let attrs = || attrs(&sig, self.panic_strategy, function.abi);
        // A core extern bridge can name the same definition supplied by
        // the separately compiled builtin object. Keep one declaration.
        if declared.insert(name.clone()) {
            declarations.push(FuncDecl {
                name,
                sig: self.instance_signature(instance, &sig, false),
                attrs: attrs(),
            });
        }
        if self.has_pointer_wrapper(instance) {
            let pointer_name = self.pointer_symbol(instance);
            if declared.insert(pointer_name.clone()) {
                declarations.push(FuncDecl {
                    name: pointer_name,
                    sig: self.instance_signature(instance, &sig, true),
                    attrs: attrs(),
                });
            }
        }
    }

    fn instance_signature(
        &self,
        instance: Instance,
        sig: &FnSig,
        pointer_wrapper: bool,
    ) -> Signature {
        let variadic = self.hir.items.functions[instance.function].is_variadic;
        let mut signature = self.convention(instance).signature(
            &self.typed.sigs,
            &self.layouts,
            sig,
            variadic,
            self.target,
        );
        if !pointer_wrapper && self.takes_location(instance) {
            signature.params.push(AbiParam::new(Type::Ptr));
        }
        signature
    }

    /// The parameters of `instance` that rustc marks `noalias`: a unique
    /// reference, unless something may hold pointers into its pinned target,
    /// and a shared one whose target has no interior mutability.
    fn restricted_params(&mut self, instance: Instance, sig: &FnSig) -> Vec<u32> {
        let items = &self.hir.items;
        let sigs = &self.typed.sigs;
        let convention = self.convention(instance);
        let exclusive = &mut self.exclusive_references;
        convention.restricted_params(sigs, &self.layouts, sig, self.target, |reference| {
            *exclusive.entry(reference).or_insert_with(|| {
                let TyKind::Ref(mutability, target) = reference.kind() else {
                    unreachable!("only references are asked for");
                };
                match mutability {
                    Mutability::Mut => {
                        items
                            .lang_traits
                            .get(&flux_intern::sym::unpin)
                            .is_some_and(|&unpin| {
                                let goal = Predicate {
                                    self_ty: target,
                                    trait_ref: TraitRef {
                                        trait_: unpin,
                                        name: items.traits[unpin].name,
                                        args: Ty::list(&[]),
                                    },
                                };
                                flux_solve::traits::holds(items, sigs, &[], goal)
                            })
                    }
                    Mutability::Not => {
                        !flux_solve::traits::has_interior_mutability(items, sigs, target)
                    }
                }
            })
        })
    }

    /// Whether `instance` takes where it is called from, as a pointer
    /// to a `Location` after its parameters: a Rust `#[track_caller]`
    /// function does. `extern "C"` functions never append a hidden location
    /// parameter. Pointers to it name its pointer wrapper instead.
    fn takes_location(&self, instance: Instance) -> bool {
        let function = &self.hir.items.functions[instance.function];
        function.track_caller && !function.abi.is_c()
    }

    /// Whether a second copy of `instance` without a location parameter
    /// serves calls through pointers, whose signature has no room for one.
    /// Another object may take the address of a function that this one
    /// compiles separately.
    fn has_pointer_wrapper(&self, instance: Instance) -> bool {
        self.takes_location(instance)
            && (self.compilation.is_some() || self.collected.reified.contains(&instance))
    }

    fn pointer_symbol(&self, instance: Instance) -> String {
        let mut symbol = instance_symbol(self.hir, self.symbols, instance);
        if self.has_pointer_wrapper(instance) {
            symbol.push_str(".__flux_reify");
        }
        symbol
    }
}

struct Lower<'a, 'c, 'f> {
    ctx: &'c mut Ctx<'a>,
    sigs: &'a Signatures,
    body: &'c Body,
    scan_activity: Option<string_membership::LocalActivity>,
    /// The file the body's ranges are in.
    file: flux_hir::FileId,
    convention: Convention,
    /// Whether the function takes where it was called from.
    takes_location: bool,
    /// The `Location` data object of a pointer wrapper's definition.
    definition: Option<String>,
    /// That parameter, a pointer to a `Location`.
    caller_location: Option<Value>,
    b: FunctionBuilder<'f>,
    /// The keel block for each MIR block.
    blocks: Vec<Block>,
    /// The keel variables of each MIR local held in variables, one per
    /// leaf.
    vars: Vec<SliceId<Variable>>,
    variable_lists: SlicePool<Variable>,
    /// The storage address of each local that is borrowed or lives in memory.
    slots: Vec<Option<Value>>,
    /// Where to store the return value, and its layout, when it is
    /// returned through memory.
    sret: Option<(Value, Layout)>,
    /// Fresh, unborrowed locals whose storage can receive a call result.
    direct_sret: Vec<bool>,
    /// The return place can have several definitions along different exits.
    return_slot_unborrowed: bool,
    /// Locals stored in the field of the aggregate they are moved into.
    placed: Vec<bool>,
    /// Locals that never get a value; empty if the body has none.
    uninit: Vec<bool>,
    callees: FxHashMap<Instance, FuncRef>,
    /// Reduced alignment of addresses derived from packed storage.
    address_align: FxHashMap<Value, u64>,
    /// Calls `abort`; shared by every failed assertion.
    panic_block: Option<Block>,
    unwind_action: flux_mir::UnwindAction,
    exception_slot: Option<Value>,
    /// The landing pad of each cleanup target and clause, or of termination.
    landing_blocks: FxHashMap<(Option<flux_mir::BasicBlock>, bool), Block>,
    cleanup_propagates: Option<Vec<bool>>,
    cleanups: Option<unwind::Cleanups>,
}

/// The size from which array constants that are only read element by element
/// are read from read-only data.
const MIN_SHARED_CONSTANT_BYTES: u64 = 32;
/// The size from which array constants are copied from read-only data rather
/// than stored element by element.
const MIN_COPIED_CONSTANT_BYTES: u64 = 128;

impl Lower<'_, '_, '_> {
    fn body(mut self) -> FunctionBuilderContext {
        let body = self.body;
        let sigs = self.sigs;
        // The parameters are stored where they live first, which may
        // take blocks of its own (an enum's variants), then `bb0` runs.
        let entry = self.b.create_block();
        self.blocks = body.blocks.iter().map(|_| self.b.create_block()).collect();
        let memory = memory_storage(body, sigs);
        let deferred_copy = deferred_copy::plan(&mut self, &memory);
        let MemoryStorage {
            borrowed,
            definitions,
            uses,
            table_constants,
            roots,
            fields,
            ..
        } = memory;
        let mut placed = vec![None; body.locals.len()];
        for &(src, dest, field) in &fields {
            placed[src] = Some((dest, field));
        }
        self.placed = placed.iter().map(Option::is_some).collect();
        self.direct_sret = definitions
            .iter()
            .zip(&borrowed)
            .map(|(&n, &borrowed)| n == 1 && !borrowed)
            .collect();
        self.allow_fresh_return_slots(&borrowed, &definitions);
        self.find_uninit_locals(&borrowed);
        if self.ctx.specialize_string_scans {
            self.scan_activity = Some(string_membership::LocalActivity { definitions, uses });
        }
        self.return_slot_unborrowed = !borrowed[Body::RETURN.index()];
        self.b.switch_to_block(entry);
        self.cleanups = unwind::Cleanups::of(body);
        let lands = match &self.cleanups {
            Some(cleanups) => cleanups.lands(body),
            None => body.has_unwind(),
        };
        if lands {
            self.exception_slot = Some(self.aligned_slot(8, 8));
        }
        // A memory return is built directly in the caller's return slot.
        // Its input operands still have their own by-value storage.
        if let Return::Sret(layout) | Return::Memory(layout) = self.convention.result(
            sigs,
            &self.ctx.layouts,
            body.locals[Body::RETURN].ty,
            self.ctx.target,
        ) {
            let pointer = self.b.append_block_param(entry, Type::Ptr);
            self.sret = Some((pointer, layout));
        }
        let mut storage = Storage {
            types: body.locals.iter().map(|(_, decl)| decl.ty).collect(),
            roots,
            placed,
            addresses: vec![None; body.locals.len()],
        };
        let mut shared_tables = FxHashSet::default();
        for (local, constant) in table_constants {
            let Constant::Item { id, args, ty } = constant else {
                unreachable!("only named array constants are candidates");
            };
            // The optimizer keeps small arrays in registers.
            if self.ctx.layouts.of(ty).size < MIN_SHARED_CONSTANT_BYTES
                || borrowed[local.index()]
                    && flux_solve::traits::has_interior_mutability(&self.ctx.hir.items, sigs, ty)
            {
                continue;
            }
            let Some(value) = self.ctx.constant_item_value(id, args) else {
                continue;
            };
            let name = self.ctx.promoted(&value, ty);
            let data = self.b.import_data(&name);
            storage.addresses[local.index()] =
                Some(self.b.ins().symbol_addr(keel_ir::Symbol::Data(data)));
            shared_tables.insert(local);
        }
        let forwarded_write = if self.convention.is_c() {
            None
        } else {
            forwarded_write_parameter(body, sigs, &storage.roots)
        };
        for (local, decl) in body.locals.iter() {
            if forwarded_write
                .is_some_and(|param| storage.roots[local.index()] == storage.roots[param.index()])
            {
                self.slots.push(None);
                self.vars.push(SliceId::default());
            } else if storage.placed[local.index()].is_some()
                || borrowed[local.index()]
                || is_memory(sigs, decl.ty)
            {
                let root = storage.roots[local.index()];
                let address = self.storage(root, &mut storage);
                self.slots.push(Some(address));
                self.vars.push(SliceId::default());
            } else {
                let vars = self
                    .variable_lists
                    .alloc(leaves_of(sigs, decl.ty).into_iter().map(|leaf| {
                        self.b
                            .declare_var(keel_type(leaf).expect("leaves are scalars"))
                    }));
                self.slots.push(None);
                self.vars.push(vars);
            }
        }
        let mut deferred_source = None;
        for param in body.params() {
            let ty = body.locals[param].ty;
            if deferred_copy.is_some_and(|plan| plan.argument == param) {
                let incoming = self.b.append_block_param(entry, Type::Ptr);
                let address = self.b.declare_var(Type::Ptr);
                self.b.def_var(address, incoming);
                deferred_source = Some((incoming, address));
                continue;
            }
            match self
                .convention
                .argument(sigs, &self.ctx.layouts, ty, self.ctx.target)
            {
                Argument::Ignore => continue,
                Argument::Indirect | Argument::ByVal(_) => {
                    let pointer = self.b.append_block_param(entry, Type::Ptr);
                    let values = self.load(Location::Memory(pointer), ty);
                    self.write(&param.into(), &values);
                    continue;
                }
                Argument::Scalar(scalar) => {
                    let value = self.b.append_block_param(entry, keel_type(scalar).unwrap());
                    let values = self.decode_c_scalar(value, scalar, ty);
                    self.write(&param.into(), &values);
                    continue;
                }
                Argument::Direct => {}
            }
            if Some(param) == forwarded_write {
                let pointer = self.b.append_block_param(entry, Type::Ptr);
                let root = storage.roots[param.index()];
                for (local, &representative) in storage.roots.iter().enumerate() {
                    if representative == root {
                        self.slots[local] = Some(pointer);
                    }
                }
                continue;
            }
            let leaves = leaves_of(sigs, body.locals[param].ty);
            let values: Values = leaves
                .into_iter()
                .map(|leaf| {
                    let ty = keel_type(leaf).expect("leaves are scalars");
                    self.b.append_block_param(entry, ty)
                })
                .collect();
            self.write(&param.into(), &values);
        }
        if self.takes_location {
            self.caller_location = Some(self.b.append_block_param(entry, Type::Ptr));
        } else if let Some(name) = self.definition.take() {
            let data = self.b.import_data(&name);
            let location = self.b.ins().symbol_addr(keel_ir::Symbol::Data(data));
            self.caller_location = Some(location);
        }
        self.b.ins().jump(self.blocks[0], &[]);
        for (block, data) in body.blocks.iter() {
            self.b.switch_to_block(self.blocks[block.index()]);
            if self
                .cleanups
                .as_ref()
                .is_some_and(|cleanups| !cleanups.is_live(block))
            {
                // Cleanup that no call enters any more.
                self.b.ins().trap();
                continue;
            }
            for statement in &data.statements {
                if let StatementKind::Assign(dest, rvalue) = &statement.kind {
                    if shared_tables.contains(&dest.local) {
                        continue;
                    }
                    let ty = body.place_ty(dest, sigs);
                    if is_memory(sigs, ty) && self.is_uninit(rvalue) {
                        continue;
                    }
                    if is_memory(sigs, ty)
                        && let Rvalue::Aggregate(..) | Rvalue::Repeat(..) = rvalue
                    {
                        let (location, _) = self.locate(dest);
                        let Location::Memory(address) = location else {
                            unreachable!("memory types are in memory")
                        };
                        self.build_in_memory(address, rvalue, ty);
                        continue;
                    }
                    let values = self.rvalue(rvalue, ty);
                    self.write(dest, &values);
                }
            }
            if let Some(plan) = deferred_copy
                && let Some((incoming, address)) = deferred_source
            {
                let ty = body.locals[plan.argument].ty;
                if block == plan.snapshot {
                    let slot = self.slots[plan.argument.index()]
                        .expect("a deferred aggregate has stack storage");
                    self.copy(slot, incoming, ty);
                    self.b.def_var(address, slot);
                }
                if block == plan.write {
                    let TerminatorKind::Call {
                        args,
                        dest,
                        target: Some(target),
                        ..
                    } = &data.terminator.kind
                    else {
                        unreachable!("a deferred aggregate has a verified copy-out call");
                    };
                    let target_address = self.operand(&args[0])[0];
                    let source = self.b.use_var(address);
                    self.copy(target_address, source, ty);
                    self.write(dest, &[]);
                    self.b.ins().jump(self.blocks[target.index()], &[]);
                    continue;
                }
            }
            self.terminator(&data.terminator.kind, data.terminator.range.start(), block);
        }
        if let Some(panic) = self.panic_block {
            self.b.switch_to_block(panic);
            let abort = self.b.import_function("abort", Signature::new(&[], &[]));
            self.b.ins().call(abort, &[]);
            self.b.ins().trap();
        }
        self.b.seal_all_blocks();
        self.b.finalize_with_context()
    }

    /// Where `place`'s value is, and its type. Going through a pointer
    /// reads the pointer.
    fn locate(&mut self, place: &Place) -> (Location, Ty) {
        let sigs = self.sigs;
        let mut ty = PlaceTy::from(self.body.locals[place.local].ty);
        let mut location = match self.slots[place.local.index()] {
            Some(address) => Location::Memory(address),
            None => Location::Vars {
                local: place.local,
                start: 0,
                len: self.variable_lists[self.vars[place.local.index()]].len(),
            },
        };
        let mut metadata = None;
        for (i, &elem) in place.projection.iter().enumerate() {
            let elem_ty = ty.project(elem, sigs);
            location = match (elem, location) {
                (ProjectionElem::Field(field), Location::Vars { local, start, .. }) => {
                    let fields = place_fields(sigs, ty);
                    let before: usize = fields[..field as usize]
                        .iter()
                        .map(|&f| leaf_count(sigs, f))
                        .sum();
                    Location::Vars {
                        local,
                        start: start + before,
                        len: leaf_count(sigs, elem_ty.ty),
                    }
                }
                (ProjectionElem::Field(field), Location::Memory(address)) => {
                    let layout = self.ctx.layouts.of(ty.ty);
                    let dynamic_offset = metadata
                        .and_then(|metadata| self.vtable_field_offset(ty.ty, field, metadata));
                    let offset = layout.field_offset(ty.variant.unwrap_or(0), field);
                    if matches!(
                        ty.ty.kind(),
                        TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Closure(..)
                    ) {
                        self.address_align
                            .entry(address)
                            .and_modify(|a| *a = (*a).min(layout.align))
                            .or_insert(layout.align);
                    }
                    let address = if let Some(offset) = dynamic_offset {
                        let result = self.b.ins().ptradd(address, offset);
                        self.address_align.insert(result, 1);
                        result
                    } else {
                        self.offset(address, offset)
                    };
                    Location::Memory(address)
                }
                (ProjectionElem::Downcast(variant), Location::Vars { local, start, .. }) => {
                    let fields = flux_solve::variant_fields(sigs, ty.ty, variant)
                        .expect("downcasts are of enums");
                    Location::Vars {
                        local,
                        start: start + variant_start(sigs, ty.ty, variant),
                        len: fields.iter().map(|&f| leaf_count(sigs, f)).sum(),
                    }
                }
                // A variant's fields' offsets are from the enum's start.
                (ProjectionElem::Downcast(_), Location::Memory(address)) => {
                    Location::Memory(address)
                }
                (ProjectionElem::Deref | ProjectionElem::BoxDeref, location) => {
                    let values = self.load(location, ty.ty);
                    metadata = (self.sigs.metadata(elem_ty.ty) == flux_ty::Metadata::VTable)
                        .then(|| values[1]);
                    Location::Memory(values[0])
                }
                (ProjectionElem::Index(index), Location::Memory(address)) => {
                    let size = self.ctx.layouts.of(elem_ty.ty).size;
                    let index = self.read(&index.into())[0];
                    Location::Memory(self.element(address, index, size))
                }
                (
                    ProjectionElem::ConstantIndex {
                        offset, from_end, ..
                    },
                    Location::Memory(address),
                ) => {
                    let size = self.ctx.layouts.of(elem_ty.ty).size;
                    let index = if from_end {
                        // `len - offset`, the length an array's or the
                        // slice's pointer's.
                        let len = match ty.ty.kind() {
                            TyKind::Array(_, n) => {
                                self.b.ins().iconst(Type::I64, array_len(n) as i64)
                            }
                            _ => {
                                let base = Place {
                                    local: place.local,
                                    projection: place.projection.prefix(i),
                                };
                                self.slice_parts(&base)[1]
                            }
                        };
                        let offset = self.b.ins().iconst(Type::I64, i64::from(offset));
                        self.b.ins().isub(len, offset)
                    } else {
                        self.b.ins().iconst(Type::I64, i64::from(offset))
                    };
                    Location::Memory(self.element(address, index, size))
                }
                (ProjectionElem::Subslice { from, .. }, Location::Memory(address)) => {
                    let elem = match ty.ty.kind() {
                        TyKind::Array(elem, _) | TyKind::Slice(elem) => elem,
                        _ => unreachable!("subslices are of arrays and slices"),
                    };
                    let size = self.ctx.layouts.of(elem).size;
                    Location::Memory(self.offset(address, u64::from(from) * size))
                }
                (
                    ProjectionElem::Index(_)
                    | ProjectionElem::ConstantIndex { .. }
                    | ProjectionElem::Subslice { .. },
                    Location::Vars { .. },
                ) => {
                    unreachable!("arrays are in memory")
                }
            };
            ty = elem_ty;
        }
        (location, ty.ty)
    }

    /// The pointer and length of the unsized place `place` (or the
    /// pointer and vtable of a trait object): those of the pointer it is
    /// behind, or for a slice's part (`rest @ ..`), moved past its first
    /// elements and shortened by those at both ends.
    fn slice_parts(&mut self, place: &Place) -> Values {
        match &*place.projection {
            [base @ .., ProjectionElem::Subslice { from, to, .. }] => {
                let base = Place {
                    local: place.local,
                    projection: place.projection.prefix(base.len()),
                };
                let parts = self.slice_parts(&base);
                let elem = match self.body.place_ty(&base, self.sigs).kind() {
                    TyKind::Slice(elem) => elem,
                    _ => unreachable!("a slice's part is of a slice"),
                };
                let size = self.ctx.layouts.of(elem).size;
                let pointer = self.offset(parts[0], u64::from(*from) * size);
                let cut = self.b.ins().iconst(Type::I64, i64::from(from + to));
                let len = self.b.ins().isub(parts[1], cut);
                smallvec![pointer, len]
            }
            _ => {
                let deref = place
                    .projection
                    .iter()
                    .rposition(|p| matches!(p, ProjectionElem::Deref | ProjectionElem::BoxDeref))
                    .expect("DSTs are behind pointers");
                let pointer = Place {
                    local: place.local,
                    projection: place.projection.prefix(deref),
                };
                let parts = self.read(&pointer);
                let (Location::Memory(address), _) = self.locate(place) else {
                    unreachable!("DST place is in memory");
                };
                smallvec![address, parts[1]]
            }
        }
    }

    /// The integer `value` is, if it is a constant.
    fn known_integer(&self, value: Value) -> Option<i64> {
        let function = self.b.function();
        let keel_ir::ValueDef::Result(inst, _) = function.value_def(function.resolve(value)) else {
            return None;
        };
        match *function.inst_data(inst) {
            keel_ir::InstData::Iconst { imm, .. } => Some(imm),
            _ => None,
        }
    }

    /// The address of element `index` of the array or slice at
    /// `address`, whose elements are `size` bytes apart.
    fn element(&mut self, address: Value, index: Value, size: u64) -> Value {
        if size == 0 {
            return address;
        }
        // In an optimized build keel's passes find the cheap forms.
        let debug = self.ctx.debug_optimization;
        if debug && let Some(index) = self.known_integer(index) {
            return self.offset(address, (index as u64).wrapping_mul(size));
        }
        let stride = size;
        let offset = if debug && size.is_power_of_two() {
            if size == 1 {
                index
            } else {
                let shift = self
                    .b
                    .ins()
                    .iconst(Type::I64, i64::from(size.trailing_zeros()));
                self.b.ins().shl(index, shift)
            }
        } else {
            let size = self.b.ins().iconst(Type::I64, size as i64);
            self.b.ins().imul(index, size)
        };
        let result = self.b.ins().ptradd(address, offset);
        if let Some(&align) = self.address_align.get(&address) {
            self.address_align
                .insert(result, align.min(1u64 << stride.trailing_zeros()));
        }
        result
    }

    /// Copies a value of `ty`, a memory type, from `from` to `to`.
    fn copy(&mut self, to: Value, from: Value, ty: Ty) {
        let layout = self.ctx.layouts.of(ty);
        let (size, align) = (layout.size, layout.align);
        if size == 0 || to == from {
            return;
        }
        // A vector stays in a vector register, whatever its lanes.
        if let Some(packed) = self.packed_vector(ty) {
            let flags = address_flags(&self.address_align, from, packed);
            let value = self.b.ins().load_with_flags(packed, from, flags);
            let flags = address_flags(&self.address_align, to, packed);
            self.b.ins().store_with_flags(value, to, flags);
            return;
        }
        // keel expands small copies in a pass that debug builds do not run,
        // and would call `memmove` for them.
        let keel_expands = if self.ctx.debug_optimization {
            0
        } else {
            KEEL_COPY_EXPAND_BYTES
        };
        if (keel_expands + 1..=copy_expand_bytes(self.ctx.target)).contains(&size) {
            // Every chunk is loaded before any is stored, as `memmove`.
            let mut chunks = Vec::new();
            let mut offset = 0;
            for (bytes, ty) in [
                (16, Type::Vector(keel_ir::VectorType::I8x16)),
                (8, Type::I64),
                (4, Type::I32),
                (2, Type::I16),
                (1, Type::I8),
            ] {
                while offset + bytes <= size {
                    let at = self.offset(from, offset);
                    let flags = self.chunk_flags(at, align, offset, bytes);
                    chunks.push((offset, bytes, self.b.ins().load_with_flags(ty, at, flags)));
                    offset += bytes;
                }
            }
            for (offset, bytes, value) in chunks {
                let at = self.offset(to, offset);
                let flags = self.chunk_flags(at, align, offset, bytes);
                self.b.ins().store_with_flags(value, at, flags);
            }
            return;
        }
        let len = self.b.ins().iconst(Type::I64, size as i64);
        self.b.ins().intrinsic(Intrinsic::Memmove, &[to, from, len]);
    }

    /// The type in which a vector register holds the `ty`, a vector.
    fn packed_vector(&mut self, ty: Ty) -> Option<Type> {
        let TyKind::Adt(..) = ty.kind() else {
            return None;
        };
        let layout = self.ctx.layouts.of(ty);
        let fits = matches!(layout.size, 8 | 16) && layout.align == layout.size;
        (fits && flux_ty::inline_asm::is_vector(&self.ctx.hir.items, ty))
            .then(|| neon_asm::packed(layout.size))
    }

    /// Flags for `bytes` at `at`, `offset` bytes into a value aligned
    /// to `align`.
    fn chunk_flags(&mut self, at: Value, align: u64, offset: u64, bytes: u64) -> MemoryFlags {
        let mut align = align.min(bytes);
        if offset != 0 {
            align = align.min(1 << offset.trailing_zeros());
        }
        if let Some(&known) = self.address_align.get(&at) {
            align = align.min(known);
        }
        MemoryFlags {
            align: align as u32,
            ..MemoryFlags::default()
        }
    }

    /// The leaves of the `ty` at `location`: for a memory type, its
    /// address.
    fn load(&mut self, location: Location, ty: Ty) -> Values {
        if is_memory(self.sigs, ty) {
            let Location::Memory(address) = location else {
                unreachable!("memory types are in memory")
            };
            return smallvec![address];
        }
        match location {
            Location::Vars { local, start, len } => (start..start + len)
                .map(|i| {
                    let var = self.variable_lists[self.vars[local.index()]][i];
                    self.b.use_var(var)
                })
                .collect(),
            Location::Memory(address) => self.load_value(address, ty),
        }
    }

    fn read(&mut self, place: &Place) -> Values {
        let (location, ty) = self.locate(place);
        self.load(location, ty)
    }

    fn write(&mut self, place: &Place, values: &[Value]) {
        let (location, ty) = self.locate(place);
        match location {
            Location::Vars { local, start, len } => {
                // Every declared leaf must be written; zip must not hide an
                // unresolved field shape by truncating or leaving stale values.
                assert_eq!(
                    values.len(),
                    len,
                    "lowered value for {ty} has the wrong leaf count"
                );
                for (i, &value) in (start..start + len).zip(values) {
                    let var = self.variable_lists[self.vars[local.index()]][i];
                    self.b.def_var(var, value);
                }
            }
            Location::Memory(address) if is_memory(self.sigs, ty) => {
                let size = self.ctx.layouts.of(ty).size;
                // A value with no size (`[T; 0]`) may come as no value.
                if let Some(&value) = values.first()
                    && size > 0
                {
                    self.copy(address, value, ty);
                }
            }
            Location::Memory(address) => self.store(address, ty, values),
        }
    }

    /// A new stack slot for a value of `ty`, and its address.
    fn new_slot(&mut self, ty: Ty) -> Value {
        let layout = self.ctx.layouts.of(ty);
        self.aligned_slot(layout.size, layout.align)
    }

    /// Keel's stack frame is aligned to 16 bytes. Reserve padding and
    /// round an interior pointer for types with a larger alignment.
    fn aligned_slot(&mut self, size: u64, align: u64) -> Value {
        let padding = if align > 16 { align - 1 } else { 0 };
        let reserve = u32::try_from(
            size.max(1)
                .checked_add(padding)
                .expect("stack size overflow"),
        )
        .expect("stack object exceeds the IR size limit");
        let slot = self.b.create_stack_slot(reserve, align.min(16) as u32);
        let base = self.b.ins().stack_addr(slot);
        if align <= 16 {
            return base;
        }
        let bits = self.b.ins().convert(ConvertOp::PtrToInt, Type::I64, base);
        let padding = self.b.ins().iconst(Type::I64, padding as i64);
        let upper = self.b.ins().iadd(bits, padding);
        let mask = self.b.ins().iconst(Type::I64, -(align as i64));
        let rounded = self.b.ins().and(upper, mask);
        self.b
            .ins()
            .convert(ConvertOp::IntToPtr, Type::Ptr, rounded)
    }

    /// Stores at `address` the value of `rvalue`, an aggregate or repeat
    /// expression of `ty`, a memory type: each part where it goes.
    fn build_in_memory(&mut self, address: Value, rvalue: &Rvalue, ty: Ty) {
        if matches!(
            ty.kind(),
            TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Closure(..)
        ) {
            let align = self.ctx.layouts.of(ty).align;
            self.address_align
                .entry(address)
                .and_modify(|a| *a = (*a).min(align))
                .or_insert(align);
        }
        let sigs = self.sigs;
        match rvalue {
            Rvalue::Aggregate(AggregateKind::Union(_, field), operands) => {
                let field_ty = flux_solve::fields(sigs, ty).unwrap()[*field as usize];
                let values = self.operand(&operands[0]);
                self.store(address, field_ty, &values);
            }
            Rvalue::Aggregate(AggregateKind::Array(elem), operands) => {
                let size = self.ctx.layouts.of(*elem).size;
                for (i, operand) in operands.iter().enumerate() {
                    if self.is_placed(operand) {
                        continue;
                    }
                    let values = self.operand(operand);
                    let at = self.offset(address, size * i as u64);
                    self.store(at, *elem, &values);
                }
            }
            Rvalue::Aggregate(AggregateKind::Variant(strukt, index), operands) => {
                let layout = self.ctx.layouts.of(ty);
                let fields = flux_solve::variant_fields(sigs, ty, *index).unwrap_or_default();
                for (i, (operand, &field)) in operands.iter().zip(fields).enumerate() {
                    if self.is_placed(operand) {
                        continue;
                    }
                    let values = self.operand(operand);
                    let at = self.offset(address, layout.field_offset(*index, i as u32));
                    self.store(at, field, &values);
                }
                self.store_tag(address, ty, *strukt, *index);
            }
            Rvalue::Aggregate(_, operands) => {
                let layout = self.ctx.layouts.of(ty);
                let fields = flux_solve::fields(sigs, ty).unwrap_or_default();
                for (i, (operand, &field)) in operands.iter().zip(fields).enumerate() {
                    if self.is_placed(operand) {
                        continue;
                    }
                    let values = self.operand(operand);
                    let at = self.offset(address, layout.field_offset(0, i as u32));
                    self.store(at, field, &values);
                }
            }
            Rvalue::Repeat(operand, count) => {
                let TyKind::Array(elem, _) = ty.kind() else {
                    unreachable!("repeats make arrays")
                };
                let values = self.operand(operand);
                self.repeat(address, elem, &values, array_len(*count));
            }
            _ => unreachable!("only aggregates are built in memory"),
        }
    }

    /// Whether `operand` is a local already stored in the field of the
    /// aggregate being built that it is moved into.
    fn is_placed(&self, operand: &Operand) -> bool {
        matches!(operand, Operand::Copy(p) | Operand::Move(p)
            if p.projection.is_empty() && self.placed[p.local.index()])
    }

    /// Stores `values`, the leaves of a `ty`, at `address`, laid out as
    /// rustc lays it out; an enum's variant is the one its first leaf,
    /// the discriminant, says.
    fn store(&mut self, address: Value, ty: Ty, values: &[Value]) {
        if matches!(
            ty.kind(),
            TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Closure(..)
        ) {
            let align = self.ctx.layouts.of(ty).align;
            self.address_align
                .entry(address)
                .and_modify(|a| *a = (*a).min(align))
                .or_insert(align);
        }
        let sigs = self.sigs;
        if is_memory(sigs, ty) {
            if let Some(&value) = values.first() {
                self.copy(address, value, ty);
            }
            return;
        }
        if is_fat(self.sigs, ty) {
            self.b.ins().store_with_flags(
                values[0],
                address,
                address_flags(&self.address_align, address, Type::Ptr),
            );
            let at = self.offset(address, 8);
            self.b.ins().store_with_flags(
                values[1],
                at,
                address_flags(&self.address_align, at, Type::I64),
            );
            return;
        }
        if let Some(variants) = flux_solve::variants(sigs, ty) {
            self.store_enum(address, ty, &variants, values);
            return;
        }
        if let Some(fields) = flux_solve::fields(sigs, ty) {
            let layout = self.ctx.layouts.of(ty);
            let mut at = 0;
            for (i, &field) in fields.iter().enumerate() {
                let count = leaf_count(sigs, field);
                let to = self.offset(address, layout.field_offset(0, i as u32));
                self.store(to, field, &values[at..at + count]);
                at += count;
            }
            return;
        }
        if let (Some(scalar), Some(&value)) = (keel_type(ty), values.first()) {
            self.b.ins().store_with_flags(
                value,
                address,
                address_flags(&self.address_align, address, scalar),
            );
        }
    }

    /// Stores an enum's leaves: the fields of the variant its
    /// discriminant says, and its tag. Variants share their bytes, so
    /// where their leaves differ there, the discriminant picks which
    /// code runs.
    fn store_enum(&mut self, address: Value, ty: Ty, variants: &[&'static [Ty]], values: &[Value]) {
        let sigs = self.sigs;
        let layout = self.ctx.layouts.of(ty);
        let TyKind::Adt(adt, _) = ty.kind() else {
            return;
        };
        let strukt = adt.strukt;
        let count = |fields: &[Ty]| -> usize { fields.iter().map(|&f| leaf_count(sigs, f)).sum() };
        let store_variant = |this: &mut Self, v: usize| {
            let mut leaf = variant_start(sigs, ty, v as u32);
            for (i, &field) in variants[v].iter().enumerate() {
                let count = leaf_count(sigs, field);
                let to = this.offset(address, layout.field_offset(v as u32, i as u32));
                this.store(to, field, &values[leaf..leaf + count]);
                leaf += count;
            }
        };
        let with_data: Vec<usize> = (0..variants.len())
            .filter(|&v| count(variants[v]) != 0)
            .collect();
        let tag = match &layout.shape {
            Shape::Enum { tag, present, .. } => tag.map(|t| (t, *present)),
            _ => None,
        };
        let Some((tag, _)) = tag else {
            // One variant may hold a value: it is that one.
            if let Shape::Enum { present, .. } = layout.shape {
                store_variant(self, present as usize);
            }
            return;
        };
        // One variant with fields, the tag outside them: its fields are
        // stored whatever the variant, which nothing else's overlap.
        if tag.encoding == TagEncoding::Direct && with_data.len() <= 1 {
            if let Some(&v) = with_data.first() {
                store_variant(self, v);
            }
            self.store_tag_of(address, ty, values[0]);
            return;
        }
        if self.store_leaves(address, ty, variants, tag, values) {
            return;
        }
        let join = self.b.create_block();
        let blocks: Vec<Block> = variants.iter().map(|_| self.b.create_block()).collect();
        let cases: Vec<(u128, Block)> = (0..variants.len())
            .map(|v| (self.ctx.discriminant(strukt, v as u32), blocks[v]))
            .collect();
        let default = *blocks.last().expect("an enum with a tag has variants");
        self.switch_bits(values[0], default, &cases);
        for (v, &block) in blocks.iter().enumerate() {
            self.b.switch_to_block(block);
            store_variant(self, v);
            self.store_tag(address, ty, strukt, v as u32);
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
    }

    /// Branches to the block of the case in `cases` (bits of `value`'s
    /// type) equal to `value`, or to `default`. keel's `switch` takes at
    /// most 64 bits, so a wider `value` is compared with each case in turn.
    fn switch_bits(&mut self, value: Value, default: Block, cases: &[(u128, Block)]) {
        if self.b.function().value_type(value) != Type::I128 {
            let cases = cases
                .iter()
                .map(|&(bits, block)| {
                    let call = BlockCall {
                        block,
                        args: Vec::new(),
                    };
                    (bits as i64, call)
                })
                .collect();
            let default = BlockCall {
                block: default,
                args: Vec::new(),
            };
            self.b.ins().switch(value, default, cases);
            return;
        }
        for &(bits, block) in cases {
            let case = self.int_const(bits, IntTy::U128);
            let equal = self.b.ins().icmp(IntCC::Eq, value, case);
            let next = self.b.create_block();
            self.b.ins().brif(equal, block, &[], next, &[]);
            self.b.switch_to_block(next);
        }
        self.b.ins().jump(default, &[]);
    }

    /// Stores the tag of variant `variant` of `ty`, an enum of `strukt`,
    /// at `address`, its fields there already.
    fn store_tag(&mut self, address: Value, ty: Ty, strukt: flux_hir::StructId, variant: u32) {
        if let Some((offset, bytes, bits)) = self.ctx.tag_store(ty, strukt, variant) {
            let int = tag_int(bytes);
            let value = self.int_const(bits, int);
            let at = self.offset(address, offset);
            self.b.ins().store_with_flags(
                value,
                at,
                address_flags(&self.address_align, at, int_type(int)),
            );
        }
    }

    /// Stores a direct tag, `discriminant` (of the enum's discriminant
    /// type) truncated or extended to its width. A tag widened to a
    /// field's alignment is wider than the discriminant.
    fn store_tag_of(&mut self, address: Value, ty: Ty, value: Value) {
        let layout = self.ctx.layouts.of(ty);
        let Shape::Enum { tag: Some(tag), .. } = layout.shape else {
            return;
        };
        let from = discriminant(self.sigs, ty);
        let int = tag_int(tag.bytes);
        let value = if int.bits() < from.bits() {
            self.b.ins().trunc(int_type(int), value)
        } else if int.bits() == from.bits() {
            value
        } else if from.is_signed() {
            self.b.ins().sext(int_type(int), value)
        } else {
            self.b.ins().uext(int_type(int), value)
        };
        let at = self.offset(address, tag.offset);
        self.b.ins().store_with_flags(
            value,
            at,
            address_flags(&self.address_align, at, int_type(int)),
        );
    }

    /// The discriminant of the enum `ty` at `address`, of its
    /// discriminant type: the tag extended, or decoded from the niche.
    fn load_discriminant(&mut self, address: Value, ty: Ty) -> Value {
        let layout = self.ctx.layouts.of(ty);
        self.address_align
            .entry(address)
            .and_modify(|a| *a = (*a).min(layout.align))
            .or_insert(layout.align);
        let leaf = discriminant(self.sigs, ty);
        let TyKind::Adt(adt, _) = ty.kind() else {
            return self.int_const(0, leaf);
        };
        let strukt = adt.strukt;
        let (tag, present) = match &layout.shape {
            Shape::Enum { tag, present, .. } => (*tag, *present),
            _ => (None, 0),
        };
        let Some(tag) = tag else {
            let bits = self.ctx.discriminant(strukt, present);
            return self.int_const(bits, leaf);
        };
        let int = tag_int(tag.bytes);
        let at = self.offset(address, tag.offset);
        let raw = self.b.ins().load_with_flags(
            int_type(int),
            at,
            address_flags(&self.address_align, at, int_type(int)),
        );
        // `raw` in the discriminant's type.
        let widen = |this: &mut Self, value: Value, signed: bool| -> Value {
            if leaf.bits() > int.bits() {
                if signed {
                    this.b.ins().sext(int_type(leaf), value)
                } else {
                    this.b.ins().uext(int_type(leaf), value)
                }
            } else if leaf.bits() < int.bits() {
                this.b.ins().trunc(int_type(leaf), value)
            } else {
                value
            }
        };
        match tag.encoding {
            TagEncoding::Direct => widen(self, raw, tag.signed),
            TagEncoding::Niche {
                untagged,
                first,
                last,
                start,
            } => {
                let start = self.int_const(start, int);
                if first == last && first != untagged {
                    let bits = [first, untagged].map(|v| self.ctx.discriminant(strukt, v));
                    // Option's discriminant is whether the tag differs.
                    if bits == [0, 1] && leaf.bits() > 8 {
                        let is_some = self.b.ins().icmp(IntCC::Ne, raw, start);
                        return self.b.ins().uext(int_type(leaf), is_some);
                    }
                    let is = self.b.ins().icmp(IntCC::Eq, raw, start);
                    let [niche, untagged] = bits.map(|bits| self.int_const(bits, leaf));
                    return self.b.ins().select(is, niche, untagged);
                }
                let relative = self.b.ins().isub(raw, start);
                let span = self.int_const(u128::from(last - first), int);
                let in_niche = self.b.ins().icmp(IntCC::Ule, relative, span);
                let untagged_bits = self.ctx.discriminant(strukt, untagged);
                let mut result = self.int_const(untagged_bits, leaf);
                // Discriminants that are the variants' indices, as they
                // are without explicit ones: the niche's offset plus the
                // first index, unless it is the untagged variant's.
                if (first..=last)
                    .chain([untagged])
                    .all(|v| self.ctx.discriminant(strukt, v) == u128::from(v))
                {
                    let mut is = in_niche;
                    if (first..=last).contains(&untagged) {
                        let index = self.int_const(u128::from(untagged - first), int);
                        let other = self.b.ins().icmp(IntCC::Ne, relative, index);
                        is = self.b.ins().and(is, other);
                    }
                    let index = widen(self, relative, false);
                    let first = self.int_const(u128::from(first), leaf);
                    let value = self.b.ins().iadd(index, first);
                    return self.b.ins().select(is, value, result);
                }
                for v in first..=last {
                    if v == untagged {
                        continue;
                    }
                    let index = self.int_const(u128::from(v - first), int);
                    let is = self.b.ins().icmp(IntCC::Eq, relative, index);
                    let is = self.b.ins().and(is, in_niche);
                    let bits = self.ctx.discriminant(strukt, v);
                    let value = self.int_const(bits, leaf);
                    result = self.b.ins().select(is, value, result);
                }
                result
            }
        }
    }

    /// The leaves of a `ty` at `address`: for an enum, its discriminant,
    /// then every variant's fields, those of the variants it does not
    /// hold meaningless.
    fn load_value(&mut self, address: Value, ty: Ty) -> Values {
        let mut out = Values::new();
        self.load_into(address, ty, &mut out);
        out
    }

    fn load_into(&mut self, address: Value, ty: Ty, out: &mut Values) {
        if matches!(
            ty.kind(),
            TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Closure(..)
        ) {
            let align = self.ctx.layouts.of(ty).align;
            self.address_align
                .entry(address)
                .and_modify(|a| *a = (*a).min(align))
                .or_insert(align);
        }
        let sigs = self.sigs;
        if is_memory(sigs, ty) {
            out.push(address);
            return;
        }
        if is_fat(self.sigs, ty) {
            out.push(self.b.ins().load_with_flags(
                Type::Ptr,
                address,
                address_flags(&self.address_align, address, Type::Ptr),
            ));
            let at = self.offset(address, 8);
            let meta = if is_dyn_ptr(sigs, ty) {
                Type::Ptr
            } else {
                Type::I64
            };
            out.push(self.b.ins().load_with_flags(
                meta,
                at,
                address_flags(&self.address_align, at, meta),
            ));
            return;
        }
        if let Some(variants) = flux_solve::variants(sigs, ty) {
            // An empty enum has no discriminant or scalar leaves. It may be
            // a field of an inactive variant whose flattened leaves we load.
            if variants.is_empty() {
                return;
            }
            let discriminant = self.load_discriminant(address, ty);
            out.push(discriminant);
            self.load_variants(address, ty, &variants, discriminant, out);
            return;
        }
        if let Some(fields) = flux_solve::fields(sigs, ty) {
            let layout = self.ctx.layouts.of(ty);
            for (i, &field) in fields.iter().enumerate() {
                let at = self.offset(address, layout.field_offset(0, i as u32));
                self.load_into(at, field, out);
            }
            return;
        }
        if let Some(scalar) = keel_type(ty) {
            out.push(self.b.ins().load_with_flags(
                scalar,
                address,
                address_flags(&self.address_align, address, scalar),
            ));
        }
    }

    /// Stores `count` copies of `values`, the leaves of an `elem`, from
    /// `address` on: unrolled when there are few, else in a loop.
    fn repeat(&mut self, address: Value, elem: Ty, values: &[Value], count: u64) {
        let size = self.ctx.layouts.of(elem).size;
        if size == 0 {
            return;
        }
        if count <= 8 {
            for i in 0..count {
                let at = self.offset(address, size * i);
                self.store(at, elem, values);
            }
            return;
        }
        let total = self.b.ins().iconst(Type::I64, (size * count) as i64);
        if let Some(byte) = self.repeated_byte(elem, values) {
            self.b
                .ins()
                .intrinsic(Intrinsic::Memset, &[address, byte, total]);
            return;
        }
        // for (p = address; p != end; p += size) *p = value
        let head = self.b.create_block();
        let body = self.b.create_block();
        let exit = self.b.create_block();
        let end = self.b.ins().ptradd(address, total);
        self.b.ins().jump(head, &[address]);
        self.b.switch_to_block(head);
        let at = self.b.append_block_param(head, Type::Ptr);
        let done = self.b.ins().icmp(IntCC::Eq, at, end);
        self.b.ins().brif(done, exit, &[], body, &[]);
        self.b.switch_to_block(body);
        self.store(at, elem, values);
        let next = self.offset(at, size);
        self.b.ins().jump(head, &[next]);
        self.b.switch_to_block(exit);
    }

    /// The byte that fills memory with copies of `values`, the leaves of a
    /// `ty`: the only one of a one-byte scalar, or zero where all are zero.
    fn repeated_byte(&mut self, ty: Ty, values: &[Value]) -> Option<Value> {
        // An enum's leaves aren't its bytes.
        fn is_plain(sigs: &Signatures, ty: Ty) -> bool {
            if is_memory(sigs, ty) || is_fat(sigs, ty) || flux_solve::variants(sigs, ty).is_some() {
                return false;
            }
            match flux_solve::fields(sigs, ty) {
                Some(fields) => fields.iter().all(|&field| is_plain(sigs, field)),
                None => keel_type(ty).is_some(),
            }
        }
        if !is_plain(self.sigs, ty) {
            return None;
        }
        let function = self.b.function();
        if let [value] = *values
            && function.value_type(value) == Type::I8
            && self.ctx.layouts.of(ty).size == 1
        {
            return Some(value);
        }
        let is_zero = |&value: &Value| {
            let keel_ir::ValueDef::Result(inst, _) = function.value_def(function.resolve(value))
            else {
                return false;
            };
            match *function.inst_data(inst) {
                keel_ir::InstData::Iconst { imm, .. } => imm == 0,
                keel_ir::InstData::Fconst { bits, .. } => bits == 0,
                _ => false,
            }
        };
        if !values.iter().all(is_zero) {
            return None;
        }
        Some(self.b.ins().iconst(Type::I8, 0))
    }

    /// An operand's leaves.
    fn operand(&mut self, operand: &Operand) -> Values {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.read(place),
            Operand::Const(
                Constant::Item { id, args, ty } | Constant::ItemRef { id, args, ty },
            ) => {
                let Some(value) = self.ctx.constant_item_value(*id, args) else {
                    // Reported once code generation is done.
                    return self.zeroes(*ty);
                };
                let value = if matches!(operand, Operand::Const(Constant::ItemRef { .. })) {
                    flux_mir::eval::Value::Ref(Arc::new(value))
                } else {
                    value
                };
                if is_memory(self.sigs, *ty) {
                    let address = self.new_slot(*ty);
                    self.store_value(address, &value, *ty);
                    return smallvec![address];
                }
                let mut leaves = Values::new();
                self.value_leaves(&value, *ty, &mut leaves);
                leaves
            }
            Operand::Const(Constant::Inline { index, ty }) => {
                let value = self
                    .ctx
                    .evaluator
                    .eval_inline_constant(
                        &self.body.inline_constants[*index as usize],
                        &[],
                        Default::default(),
                    )
                    .expect("inline constant passed instance collection");
                if is_memory(self.sigs, *ty) {
                    let address = self.new_slot(*ty);
                    self.store_value(address, &value, *ty);
                    return smallvec![address];
                }
                let mut leaves = Values::new();
                self.value_leaves(&value, *ty, &mut leaves);
                leaves
            }
            // A reference to a slice or `str` is two leaves.
            Operand::Const(Constant::Promoted { index, ty }) => {
                let value = flux_mir::eval::Value::Ref(Arc::new(
                    self.body.promoted[*index as usize].clone(),
                ));
                let mut leaves = Values::new();
                self.value_leaves(&value, *ty, &mut leaves);
                leaves
            }
            Operand::Const(Constant::CStr(index)) => {
                let pointer = self
                    .constant(Constant::CStr(*index))
                    .expect("C string constants have a data pointer");
                // CStr stores the byte length including its terminating NUL.
                let len = self.body.c_strings[*index as usize].len() + 1;
                let len = self.int_const(len as u128, IntTy::Usize);
                smallvec![pointer, len]
            }
            Operand::Const(constant) => self.constant(*constant).into_iter().collect(),
        }
    }

    /// Stores `value`, a constant of type `ty`, at `address`.
    fn store_value(&mut self, address: Value, value: &flux_mir::eval::Value, ty: Ty) {
        use flux_mir::eval::Value as V;
        if matches!(value, V::Uninit(_)) {
            return;
        }
        if let V::ByteFill { byte, .. } = value {
            self.fill_memory(address, ty, *byte);
            return;
        }
        if matches!(value, V::Memory { .. }) {
            self.copy_constant_storage(address, value, ty);
            return;
        }
        let sigs = self.sigs;
        if !is_memory(sigs, ty) {
            let mut leaves = Values::new();
            self.value_leaves(value, ty, &mut leaves);
            self.store(address, ty, &leaves);
            return;
        }
        let layout = self.ctx.layouts.of(ty);
        match (value, ty.kind()) {
            (V::Union { field, value }, _) => {
                let ty = flux_solve::fields(sigs, ty).unwrap()[*field as usize];
                self.store_value(address, value, ty);
            }
            (V::UnionBytes(_), _) => {
                self.copy_constant_storage(address, value, ty);
            }
            (V::Aggregate(elements), TyKind::Array(elem, _)) => {
                let size = self.ctx.layouts.of(elem).size;
                if layout.size >= MIN_COPIED_CONSTANT_BYTES {
                    self.copy_constant_storage(address, value, ty);
                    return;
                }
                for (i, element) in elements.iter().enumerate() {
                    let at = self.offset(address, size * i as u64);
                    self.store_value(at, element, elem);
                }
            }
            (V::Aggregate(fields), _) => {
                let types = flux_solve::fields(sigs, ty).unwrap_or_default();
                for (i, (field, &field_ty)) in fields.iter().zip(types).enumerate() {
                    let at = self.offset(address, layout.field_offset(0, i as u32));
                    self.store_value(at, field, field_ty);
                }
            }
            (
                V::Variant {
                    strukt,
                    index,
                    fields,
                },
                _,
            ) => {
                let types = flux_solve::variant_fields(sigs, ty, *index).unwrap_or_default();
                for (i, (field, &field_ty)) in fields.iter().zip(types).enumerate() {
                    let at = self.offset(address, layout.field_offset(*index, i as u32));
                    self.store_value(at, field, field_ty);
                }
                self.store_tag(address, ty, *strukt, *index);
            }
            _ => unreachable!("memory types are aggregates"),
        }
    }

    fn copy_constant_storage(&mut self, address: Value, value: &flux_mir::eval::Value, ty: Ty) {
        let name = self.ctx.promoted(value, ty);
        let data = self.b.import_data(&name);
        let source = self.b.ins().symbol_addr(keel_ir::Symbol::Data(data));
        self.copy(address, source, ty);
    }

    /// Zero leaves of type `ty`: a value for code that is never output.
    fn zeroes(&mut self, ty: Ty) -> Values {
        if is_memory(self.sigs, ty) {
            return smallvec![self.new_slot(ty)];
        }
        leaves_of(self.sigs, ty)
            .into_iter()
            .filter_map(keel_type)
            .map(|t| {
                // keel has no pointer constants: a null pointer is an
                // integer converted.
                if t == Type::Ptr {
                    let zero = self.b.ins().iconst(Type::I64, 0);
                    self.b
                        .ins()
                        .convert(keel_ir::ConvertOp::IntToPtr, Type::Ptr, zero)
                } else if t == Type::F32 {
                    self.b.ins().f32const(0.0)
                } else if t == Type::F64 {
                    self.b.ins().f64const(0.0)
                } else {
                    self.b.ins().iconst(t, 0)
                }
            })
            .collect()
    }

    fn fill_memory(&mut self, address: Value, ty: Ty, byte: u8) {
        let size = self.ctx.layouts.of(ty).size;
        if size != 0 {
            let byte = self.b.ins().iconst(Type::I8, i64::from(byte));
            let bytes = self.b.ins().iconst(Type::I64, size as i64);
            self.b
                .ins()
                .intrinsic(Intrinsic::Memset, &[address, byte, bytes]);
        }
    }

    fn filled_leaves(&mut self, ty: Ty, byte: u8) -> Values {
        let address = self.new_slot(ty);
        self.fill_memory(address, ty, byte);
        self.load(Location::Memory(address), ty)
    }

    /// A constant item's value, of type `ty`, as leaves.
    fn value_leaves(&mut self, value: &flux_mir::eval::Value, ty: Ty, out: &mut Values) {
        use flux_mir::eval::Value as V;
        match value {
            V::Uninit(_) => out.extend(self.zeroes(ty)),
            V::ByteFill { byte, .. } => out.extend(self.filled_leaves(ty, *byte)),
            V::Float { bits, ty } => out.push(self.float_const(*bits, *ty)),
            V::Int { bits, ty } => out.push(self.int_const(*bits, *ty)),
            V::RawAddr(address) => {
                let bits = self.int_const(u128::from(*address), IntTy::Usize);
                out.push(
                    self.b
                        .ins()
                        .convert(keel_ir::ConvertOp::IntToPtr, Type::Ptr, bits),
                );
            }
            V::Bool(b) => out.push(self.b.ins().iconst(Type::I8, i64::from(*b))),
            V::Function(instance) => {
                let callee = self.pointer_callee(instance.function, instance.args);
                out.push(self.b.ins().symbol_addr(keel_ir::Symbol::Func(callee)));
            }
            V::DynPointer {
                pointer,
                concrete,
                object,
                mutable,
            } => {
                self.value_leaves(pointer, Ty::new(TyKind::Ref(*mutable, *concrete)), out);
                let vtable = self.ctx.vtable(*object, *concrete);
                let data = self.b.import_data(&vtable);
                out.push(self.b.ins().symbol_addr(keel_ir::Symbol::Data(data)));
            }
            V::Static(id) => {
                out.push(self.static_addr(*id));
                if let Some(len) = static_slice_metadata(self.sigs, ty, self.sigs.consts[*id]) {
                    out.push(self.int_const(u128::from(len), IntTy::Usize));
                }
            }
            V::StaticPart { id, path } => {
                let (offset, stored) = self.ctx.static_part(*id, path);
                let address = self.static_addr(*id);
                out.push(self.offset(address, offset));
                if let Some(len) = static_slice_metadata(self.sigs, ty, stored) {
                    out.push(self.int_const(u128::from(len), IntTy::Usize));
                }
            }
            V::FramePointer { .. } | V::InteriorRef(_) => {
                unreachable!("escaping transient borrows are rejected")
            }
            V::PointerOffset {
                pointer,
                source,
                offset,
                len,
                ..
            } => {
                let mut original = Values::new();
                self.value_leaves(pointer, *source, &mut original);
                out.push(self.offset(original[0], *offset));
                if self.ctx.layouts.of(ty).size > 8 {
                    out.push(self.int_const(
                        u128::from(len.expect("wide offset pointer has metadata")),
                        IntTy::Usize,
                    ));
                }
            }
            V::PointerView {
                pointer, source, ..
            } => {
                let mut original = Values::new();
                self.value_leaves(pointer, *source, &mut original);
                let count = (self.ctx.layouts.of(ty).size / 8) as usize;
                assert!(count <= original.len());
                out.extend(original.into_iter().take(count));
            }
            V::Ref(pointee) => {
                let (symbol, len) = self.ctx.referenced(pointee, ty);
                let data = self.b.import_data(&symbol);
                out.push(self.b.ins().symbol_addr(keel_ir::Symbol::Data(data)));
                if let Some(len) = len {
                    out.push(self.int_const(u128::from(len), IntTy::Usize));
                }
            }
            V::Union { .. } | V::UnionBytes(_) | V::Memory { .. } => {
                unreachable!("union values use memory storage")
            }
            V::Aggregate(fields) => {
                let types = flux_solve::fields(self.sigs, ty).unwrap_or_default();
                for (field, &field_ty) in fields.iter().zip(types) {
                    self.value_leaves(field, field_ty, out);
                }
            }
            V::Variant {
                strukt,
                index,
                fields,
            } => {
                let types = flux_solve::variant_fields(self.sigs, ty, *index).unwrap_or_default();
                let mut payload = Values::new();
                for (field, &field_ty) in fields.iter().zip(types) {
                    self.value_leaves(field, field_ty, &mut payload);
                }
                out.extend(self.variant_leaves(ty, *strukt, *index, payload));
            }
        }
    }

    /// A scalar operand's value; `None` for `()`.
    fn scalar(&mut self, operand: &Operand) -> Option<Value> {
        self.operand(operand).first().copied()
    }

    fn float_const(&mut self, bits: u64, ty: flux_ty::FloatTy) -> Value {
        match ty {
            flux_ty::FloatTy::F32 => self.b.ins().f32const(f32::from_bits(bits as u32)),
            flux_ty::FloatTy::F64 => self.b.ins().f64const(f64::from_bits(bits)),
        }
    }

    fn constant(&mut self, constant: Constant) -> Option<Value> {
        match constant {
            Constant::Float { bits, ty } => Some(self.float_const(bits, ty)),
            Constant::Int { bits, ty } => Some(self.int_const(bits, ty)),
            Constant::Bool(value) => Some(self.b.ins().iconst(Type::I8, i64::from(value))),
            Constant::Char(c) => Some(self.b.ins().iconst(Type::I32, i64::from(u32::from(c)))),
            Constant::Unit | Constant::FnItem(_) => None,
            Constant::CStr(index) => {
                let name = self.ctx.c_string(&self.body.c_strings[index as usize]);
                let data = self.b.import_data(&name);
                Some(self.b.ins().symbol_addr(keel_ir::Symbol::Data(data)))
            }
            Constant::Item { .. } | Constant::ItemRef { .. } | Constant::Inline { .. } => {
                unreachable!("handled by `operand`")
            }
            Constant::TyConst { .. } => unreachable!("monomorphized constants are known"),
            Constant::Static { id, .. } => Some(self.static_addr(id)),
            Constant::Promoted { index, ty } => {
                let pointee = match ty.kind() {
                    TyKind::Ref(_, pointee) => pointee,
                    _ => unreachable!("promoted constants are references"),
                };
                let value = self.body.promoted[index as usize].clone();
                let name = self.ctx.promoted(&value, pointee);
                let data = self.b.import_data(&name);
                Some(self.b.ins().symbol_addr(keel_ir::Symbol::Data(data)))
            }
            Constant::Fn { function, args, .. } => {
                let callee = self.pointer_callee(function, args);
                Some(self.b.ins().symbol_addr(keel_ir::Symbol::Func(callee)))
            }
        }
    }

    /// The address of static `id`.
    fn static_addr(&mut self, id: flux_hir::ConstId) -> Value {
        let name = self.ctx.constant_storage(id);
        let data = self.b.import_data(&name);
        self.b.ins().symbol_addr(keel_ir::Symbol::Data(data))
    }

    /// An integer constant from its bits; 128-bit values that do not fit
    /// a sign-extended `i64` immediate are built from two halves.
    fn int_const(&mut self, bits: u128, int: IntTy) -> Value {
        let ty = int_type(int);
        let as_signed = if int.bits() < 128 {
            bits as i64
        } else {
            match i64::try_from(bits as i128) {
                Ok(value) => value,
                Err(_) => {
                    let low = self.b.ins().iconst(Type::I64, bits as u64 as i64);
                    let low = self.b.ins().uext(Type::I128, low);
                    let high = self.b.ins().iconst(Type::I128, (bits >> 64) as u64 as i64);
                    let shift = self.b.ins().iconst(Type::I128, 64);
                    let high = self.b.ins().shl(high, shift);
                    return self.b.ins().or(high, low);
                }
            }
        };
        self.b.ins().iconst(ty, as_signed)
    }

    /// The leaves of an rvalue of type `ty`.
    fn rvalue(&mut self, rvalue: &Rvalue, ty: Ty) -> Values {
        match rvalue {
            Rvalue::WithAddr(pointer, address) => {
                let mut values = self.operand(pointer);
                let address = self.scalar(address).expect("address is scalar");
                // Keep the original pointer as the address calculation's base.
                // An arbitrary wrapping byte displacement changes only its
                // address; the remaining metadata leaves stay untouched.
                let original = self
                    .b
                    .ins()
                    .convert(ConvertOp::PtrToInt, Type::I64, values[0]);
                let displacement = self.b.ins().isub(address, original);
                values[0] = self.b.ins().ptradd(values[0], displacement);
                values
            }
            Rvalue::OffsetOf(container, fields) => {
                let mut ty = *container;
                let mut offset = 0u64;
                for &field in fields {
                    ty = flux_solve::traits::normalize(&self.ctx.hir.items, self.sigs, &[], ty);
                    offset += self.ctx.layouts.of(ty).field_offset(0, field);
                    ty = flux_solve::fields(self.sigs, ty).expect("checked field offset type")
                        [field as usize];
                }
                smallvec![self.int_const(offset as u128, IntTy::Usize)]
            }
            Rvalue::InlineAsm {
                template,
                registers,
                options,
                inputs,
            } => self.inline_asm(template, registers, *options, inputs, ty),
            Rvalue::Use(operand) => self.operand(operand),
            Rvalue::Aggregate(AggregateKind::Variant(strukt, index), operands) => {
                let payload = operands.iter().flat_map(|o| self.operand(o)).collect();
                self.variant_leaves(ty, *strukt, *index, payload)
            }
            Rvalue::Aggregate(_, operands) => {
                operands.iter().flat_map(|o| self.operand(o)).collect()
            }
            Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place) => {
                let (location, _) = self.locate(place);
                let tag = match location {
                    Location::Vars { local, start, .. } => {
                        let var = self.variable_lists[self.vars[local.index()]][start];
                        self.b.use_var(var)
                    }
                    Location::Memory(address) => {
                        let enum_ty = self.body.place_ty(place, self.sigs);
                        self.load_discriminant(address, enum_ty)
                    }
                };
                smallvec![tag]
            }
            // A reference to a slice is the pointer it is behind.
            Rvalue::Ref { place, .. }
                if self.sigs.is_unsized(self.body.place_ty(place, self.sigs)) =>
            {
                self.slice_parts(place)
            }
            Rvalue::Ref { place, .. } => match self.locate(place).0 {
                Location::Memory(address) => smallvec![address],
                Location::Vars { .. } => unreachable!("borrowed locals are in memory"),
            },
            Rvalue::Len { place, .. } => match self.body.place_ty(place, self.sigs).kind() {
                TyKind::Array(_, len) => {
                    smallvec![self.int_const(u128::from(array_len(len)), IntTy::Usize)]
                }
                _ => smallvec![self.slice_parts(place)[1]],
            },
            // To a trait object: the pointer and the type's vtable; from
            // one, upcast, the pointer and the supertrait's vtable, which
            // the subtrait's has.
            Rvalue::Unsize(operand, to)
                if flux_ty::shared_pointee(&self.ctx.hir.items, *to).is_some() =>
            {
                let from = self.body.operand_ty(operand, self.sigs);
                let source =
                    flux_ty::shared_pointee(&self.ctx.hir.items, from).expect("Arc or Rc source");
                let target =
                    flux_ty::shared_pointee(&self.ctx.hir.items, *to).expect("Arc or Rc target");
                // Preserve the payload address when changing its metadata.
                let values = self.operand(operand);
                let object_pair = flux_solve::object_unsize(self.sigs, source, target);
                let metadata = match (source.kind(), target.kind(), object_pair) {
                    (TyKind::Array(_, len), TyKind::Slice(_), _) => {
                        self.int_const(u128::from(array_len(len)), IntTy::Usize)
                    }
                    (_, _, Some((source, target))) if source.is_dyn() => {
                        if flux_ty::objects::same_principal(source, target)
                            || flux_ty::objects::is_auto_object(&self.ctx.hir.items, target)
                        {
                            return values;
                        }
                        let index = flux_mir::vtable::super_index(
                            &self.ctx.hir.items,
                            self.sigs,
                            source,
                            target,
                        )
                        .expect("object supertrait");
                        let address = self.offset(values[1], 8 * index as u64);
                        self.b.ins().load_with_flags(
                            Type::Ptr,
                            address,
                            address_flags(&self.address_align, address, Type::Ptr),
                        )
                    }
                    (_, _, Some((source, target))) => {
                        let name = self.ctx.vtable(target, source);
                        let data = self.b.import_data(&name);
                        self.b.ins().symbol_addr(keel_ir::Symbol::Data(data))
                    }
                    _ => unreachable!("represented Arc or Rc unsizing"),
                };
                smallvec![values[0], metadata]
            }
            Rvalue::Unsize(operand, to)
                if is_dyn_ptr(self.sigs, *to)
                    || is_dyn_box(self.sigs, *to)
                    || flux_ty::nonnull_pointee(&self.ctx.hir.items, *to)
                        .is_some_and(|p| self.sigs.metadata(p) == flux_ty::Metadata::VTable) =>
            {
                let from = self.body.operand_ty(operand, self.sigs);
                let source = pointee_of(from)
                    .or_else(|| flux_ty::nonnull_pointee(&self.ctx.hir.items, from));
                let target =
                    pointee_of(*to).or_else(|| flux_ty::nonnull_pointee(&self.ctx.hir.items, *to));
                let (Some(pointee_of), Some(object)) = (source, target) else {
                    unreachable!("unsizing is of pointers")
                };
                let (pointee_of, object) = flux_solve::object_unsize(self.sigs, pointee_of, object)
                    .expect("validated structural object unsizing");
                let mut leaves = self.operand(operand);
                // Weakening a raw pointer's mutability retains the same
                // object and vtable; it is not a supertrait upcast.
                if pointee_of == object
                    || flux_ty::objects::same_principal(pointee_of, object)
                    || pointee_of.is_dyn()
                        && flux_ty::objects::is_auto_object(&self.ctx.hir.items, object)
                {
                    return leaves;
                }
                if pointee_of.is_dyn() {
                    let index = flux_mir::vtable::super_index(
                        &self.ctx.hir.items,
                        self.sigs,
                        pointee_of,
                        object,
                    )
                    .expect("upcasting is to a supertrait");
                    let address = self.offset(leaves[1], 8 * index as u64);
                    let vtable = self.b.ins().load_with_flags(
                        Type::Ptr,
                        address,
                        address_flags(&self.address_align, address, Type::Ptr),
                    );
                    leaves[1] = vtable;
                    return leaves;
                }
                let name = self.ctx.vtable(object, pointee_of);
                let data = self.b.import_data(&name);
                let vtable = self.b.ins().symbol_addr(keel_ir::Symbol::Data(data));
                // A custom Box retains its allocator after the data address.
                leaves.insert(1, vtable);
                leaves
            }
            Rvalue::Unsize(operand, _) => {
                let from = self.body.operand_ty(operand, self.sigs);
                let len = match pointee_of(from)
                    .or_else(|| flux_ty::nonnull_pointee(&self.ctx.hir.items, from))
                    .map(|ty| self.sigs.structural_tail(ty).kind())
                {
                    Some(TyKind::Array(_, len)) => array_len(len),
                    _ => 0,
                };
                let mut values = self.operand(operand);
                values.insert(1, self.int_const(u128::from(len), IntTy::Usize));
                values
            }
            // The address of element `start`, and `end - start` elements.
            Rvalue::Subslice { slice, start, end } => {
                let elem = match self.body.operand_ty(slice, self.sigs).kind() {
                    TyKind::Ref(_, s) | TyKind::RawPtr(_, s) => {
                        s.sequence_elem().unwrap_or(Ty::UNIT)
                    }
                    _ => Ty::UNIT,
                };
                let size = self.ctx.layouts.of(elem).size;
                let pointer = self.operand(slice)[0];
                let start = self.operand(start)[0];
                let end = self.operand(end)[0];
                let address = self.element(pointer, start, size);
                let len = self.b.ins().isub(end, start);
                smallvec![address, len]
            }
            Rvalue::Repeat(..) => unreachable!("arrays are built in memory"),
            // A pointer to a slice or `str` as one to a slice or `str`
            // keeps its length; as a thin pointer, drops it.
            Rvalue::Cast(operand, to)
                if is_fat(self.sigs, self.body.operand_ty(operand, self.sigs)) =>
            {
                let mut leaves = self.operand(operand);
                if !is_fat(self.sigs, *to) {
                    leaves.truncate(1);
                }
                leaves
            }
            _ => self.scalar_rvalue(rvalue).into_iter().collect(),
        }
    }

    fn inline_asm(
        &mut self,
        template: &[flux_hir::AsmTemplatePiece],
        registers: &[flux_hir::AsmRegister],
        options: flux_hir::AsmOptions,
        inputs: &[Operand],
        result_ty: Ty,
    ) -> Values {
        use flux_hir::{AsmRegister, AsmTemplatePiece};
        let mut arguments = Vec::new();
        let mut types = Vec::new();
        let mut transports = Vec::new();
        let mut constraints = Vec::new();
        let output_count = registers
            .iter()
            .filter(|register| !register.input_only())
            .count();
        let mut input_constraints = Vec::new();
        let mut template_indices = Vec::new();
        // The value of each operand but the constants.
        let mut operand_values: SmallVec<[Option<Value>; 4]> = SmallVec::new();
        for (operand, register) in inputs.iter().zip(registers) {
            if *register == AsmRegister::Const {
                template_indices.push(usize::MAX);
                operand_values.push(None);
                continue;
            }
            let ty = self.body.operand_ty(operand, self.sigs);
            let mut value = self.operand(operand)[0];
            let original = self.b.function().value_type(value);
            let mut widened = None;
            let vector = flux_ty::inline_asm::is_vector(&self.ctx.hir.items, ty);
            if vector {
                // Rust SIMD wrappers use aggregate storage. Pack only at the
                // assembly boundary, preserving every byte of the register.
                let packed = neon_asm::packed(self.ctx.layouts.of(ty).size);
                value = self.b.ins().load_with_flags(
                    packed,
                    value,
                    address_flags(&self.address_align, value, packed),
                );
            } else if register.class() == AsmRegister::Reg && ty.as_float().is_some() {
                let int = if ty.as_float() == Some(flux_ty::FloatTy::F32) {
                    Type::I32
                } else {
                    Type::I64
                };
                value = self.b.ins().convert(ConvertOp::Bitcast, int, value);
            } else if matches!(register.class(), AsmRegister::Vreg | AsmRegister::XmmReg)
                && let Some(int) = ty.as_int()
            {
                let float = if int.bits() <= 32 {
                    Type::F32
                } else {
                    Type::F64
                };
                if int.bits() < 32 {
                    widened = Some(Type::I32);
                    value = self.b.ins().convert(ConvertOp::Uext, Type::I32, value);
                }
                value = self.b.ins().convert(ConvertOp::Bitcast, float, value);
            }
            operand_values.push(Some(value));
            let late_output = matches!(register, AsmRegister::LateOutputFixed(_));
            if !late_output {
                arguments.push(value);
            }
            let class = register.fixed().map_or_else(
                || {
                    if matches!(register.class(), AsmRegister::Reg | AsmRegister::RegByte) {
                        "r".to_owned()
                    } else {
                        "w".to_owned()
                    }
                },
                |name| format!("{{{name}}}"),
            );
            if register.input_only() {
                template_indices.push(output_count + arguments.len() - 1);
                input_constraints.push(class);
            } else {
                template_indices.push(types.len());
                if !late_output {
                    input_constraints.push(types.len().to_string());
                }
                types.push(self.b.function().value_type(value));
                transports.push((original, widened, vector.then_some(ty)));
                // A fixed late output can share a register with an input.
                // Other outputs keep the existing conservative allocation.
                constraints.push(if late_output {
                    format!("={class}")
                } else {
                    format!("=&{class}")
                });
            }
        }
        constraints.extend(input_constraints);
        if !options.nomem {
            constraints.push("~{memory}".to_owned());
        }
        if !options.preserves_flags {
            constraints.push("~{cc}".to_owned());
        }
        // Keel expands GNU register operands with percent prefixes. Intel
        // prefix syntax preserves Rust's operand order while accepting them.
        let mut text = if is_x86_64(self.ctx.target) {
            String::from(".intel_syntax prefix\n")
        } else {
            String::new()
        };
        for piece in template {
            match piece {
                AsmTemplatePiece::Text(literal) => {
                    text.push_str(&literal.as_str().replace('%', "%%"))
                }
                AsmTemplatePiece::Operand { index, modifier } => {
                    use std::fmt::Write;
                    if registers[*index as usize] == AsmRegister::Const {
                        let value = self
                            .ctx
                            .assembly_integer(self.body, &inputs[*index as usize]);
                        // Failed constant evaluation is reported after lowering.
                        text.push_str(value.as_deref().unwrap_or("0"));
                        continue;
                    }

                    let modifier = if is_x86_64(self.ctx.target) {
                        match registers[*index as usize].class() {
                            AsmRegister::RegByte => 'b',
                            AsmRegister::XmmReg => 'x',
                            _ => match modifier {
                                Some('l') => 'b',
                                Some('x') => 'w',
                                Some('e') => 'k',
                                Some('r') | None => 'q',
                                _ => unreachable!("validated x86 register modifier"),
                            },
                        }
                    } else {
                        modifier.unwrap_or(match registers[*index as usize].class() {
                            AsmRegister::Reg => 'x',
                            AsmRegister::Vreg => 'v',
                            _ => unreachable!(),
                        })
                    };
                    let index = template_indices[*index as usize];
                    write!(text, "%{modifier}[{index}]").unwrap();
                }
            }
        }
        let computes = options.nomem && output_count != 0 && is_aarch64(self.ctx.target);
        let plan = computes.then(|| {
            let types: SmallVec<[Option<Type>; 6]> = (operand_values.iter())
                .map(|value| Some(self.b.function().value_type((*value)?)))
                .collect();
            let constant = |index: usize| {
                let value = self.ctx.assembly_integer(self.body, &inputs[index])?;
                value.parse().ok()
            };
            neon_asm::plan(template, registers, &types, constant)
        });
        let transfer = is_aarch64(self.ctx.target)
            .then(|| neon_asm::transfer(template, registers))
            .flatten();
        let results = if let Some(plan) = plan.flatten() {
            self.neon_plan(&plan, &operand_values)
        } else if let Some(transfer) = transfer {
            self.neon_transfer(&transfer, &operand_values)
        } else {
            let asm = keel_ir::InlineAsm::new(&text, &constraints.join(","), &types)
                .expect("checked assembly operands");
            let instruction = self.b.ins().inline_asm(asm, &arguments);
            self.b.function().inst_results(instruction).to_vec()
        };
        // Any vector makes the whole result tuple memory-resident. Build one
        // tuple allocation, rather than returning separate vector addresses
        // that could be mistaken for the address of that entire tuple.
        let address = is_memory(self.sigs, result_ty).then(|| self.new_slot(result_ty));
        let layout = self.ctx.layouts.of(result_ty);
        let fields = flux_solve::fields(self.sigs, result_ty).unwrap_or_default();
        let mut values = Values::new();
        for (index, (mut value, (original, widened, vector))) in
            results.into_iter().zip(transports).enumerate()
        {
            let actual = self.b.function().value_type(value);
            if vector.is_none() {
                value = if let Some(wide) = widened {
                    value = self.b.ins().convert(ConvertOp::Bitcast, wide, value);
                    self.b.ins().convert(ConvertOp::Trunc, original, value)
                } else if original != actual {
                    self.b.ins().convert(ConvertOp::Bitcast, original, value)
                } else {
                    value
                };
            }
            if let Some(address) = address {
                let field = self.offset(address, layout.field_offset(0, index as u32));
                if vector.is_some() {
                    self.b.ins().store_with_flags(
                        value,
                        field,
                        address_flags(&self.address_align, field, actual),
                    );
                } else {
                    self.store(field, fields[index], &[value]);
                }
            } else {
                values.push(value);
            }
        }
        if let Some(address) = address {
            values.push(address);
        }
        values
    }

    fn scalar_rvalue(&mut self, rvalue: &Rvalue) -> Option<Value> {
        match rvalue {
            Rvalue::WithAddr(..)
            | Rvalue::OffsetOf(..)
            | Rvalue::Use(_)
            | Rvalue::InlineAsm { .. }
            | Rvalue::Aggregate(..)
            | Rvalue::Ref { .. }
            | Rvalue::Discriminant(_)
            | Rvalue::DiscriminantForDrop(_)
            | Rvalue::Len { .. }
            | Rvalue::Repeat(..)
            | Rvalue::Unsize(..)
            | Rvalue::Subslice { .. } => {
                unreachable!("not scalar operations")
            }
            Rvalue::UnaryOp(op, operand) => {
                let ty = self.body.operand_ty(operand, self.sigs);
                let value = self.scalar(operand)?;
                Some(match op {
                    UnOp::Neg if ty.as_float().is_some() => self.b.ins().fneg(value),
                    UnOp::Neg => self.b.ins().ineg(value),
                    UnOp::Not if ty == Ty::BOOL => {
                        let one = self.b.ins().iconst(Type::I8, 1);
                        self.b.ins().xor(value, one)
                    }
                    UnOp::Not => self.b.ins().bnot(value),
                })
            }
            Rvalue::BinaryOp(op, l, r) => self.binary(*op, l, r),
            Rvalue::Cast(operand, to) => {
                let from = self.body.operand_ty(operand, self.sigs);
                let value = self.scalar(operand)?;
                let to_ty = keel_type(*to)?;
                if from.as_float().is_some() || to.as_float().is_some() {
                    return Some(self.float_cast(value, from, *to));
                }
                // Pointers are 64-bit addresses: a pointer as another is
                // itself, as an integer its address truncated, and an
                // integer as a pointer is extended to 64 bits first.
                let (from_ptr, to_ptr) = (
                    from.is_pointer() || matches!(from.kind(), TyKind::FnPtr(_)),
                    to.is_pointer() || matches!(to.kind(), TyKind::FnPtr(_)),
                );
                if from_ptr && to_ptr {
                    return Some(value);
                }
                if from_ptr {
                    let address =
                        self.b
                            .ins()
                            .convert(keel_ir::ConvertOp::PtrToInt, Type::I64, value);
                    return Some(match bits(*to) {
                        64 => address,
                        128 => self.b.ins().uext(to_ty, address),
                        _ => self.b.ins().trunc(to_ty, address),
                    });
                }
                if to_ptr {
                    let address = match bits(from) {
                        64 => value,
                        128 => self.b.ins().trunc(Type::I64, value),
                        _ if from.is_signed_int() => self.b.ins().sext(Type::I64, value),
                        _ => self.b.ins().uext(Type::I64, value),
                    };
                    return Some(self.b.ins().convert(
                        keel_ir::ConvertOp::IntToPtr,
                        Type::Ptr,
                        address,
                    ));
                }
                let (from_bits, to_bits) = (bits(from), bits(*to));
                Some(if from_bits == to_bits {
                    value
                } else if to_bits < from_bits {
                    self.b.ins().trunc(to_ty, value)
                } else if from.is_signed_int() {
                    self.b.ins().sext(to_ty, value)
                } else {
                    self.b.ins().uext(to_ty, value)
                })
            }
        }
    }

    fn float_cast(&mut self, value: Value, from: Ty, to: Ty) -> Value {
        use keel_ir::ConvertOp;
        let target = keel_type(to).expect("numeric scalar");
        if from.as_int().is_some_and(|i| i.bits() == 128) {
            return self.wide_int_to_float(value, from, to);
        }
        if to.as_int().is_some_and(|i| i.bits() == 128) {
            return self.float_to_wide_int(value, from, to);
        }
        match (from.as_float(), to.as_float()) {
            (Some(a), Some(b)) if a == b => value,
            (Some(a), Some(b)) => self.b.ins().convert(
                if a.bits() < b.bits() {
                    ConvertOp::Fpext
                } else {
                    ConvertOp::Fptrunc
                },
                target,
                value,
            ),
            (None, Some(_)) => self.b.ins().convert(
                if from.is_signed_int() {
                    ConvertOp::Sitofp
                } else {
                    ConvertOp::Uitofp
                },
                target,
                value,
            ),
            (Some(_), None) => {
                let wide = if bits(to) < 32 { Type::I32 } else { target };
                let converted = self.b.ins().convert(
                    if to.is_signed_int() {
                        ConvertOp::Fptosi
                    } else {
                        ConvertOp::Fptoui
                    },
                    wide,
                    value,
                );
                if bits(to) >= 32 {
                    return converted;
                }
                let maximum = self.b.ins().iconst(
                    wide,
                    ((1u64 << (bits(to) - u32::from(to.is_signed_int()))) - 1) as i64,
                );
                let minimum = self.b.ins().iconst(
                    wide,
                    if to.is_signed_int() {
                        -(1i64 << (bits(to) - 1))
                    } else {
                        0
                    },
                );
                let below = self.b.ins().icmp(
                    if to.is_signed_int() {
                        IntCC::Slt
                    } else {
                        IntCC::Ult
                    },
                    converted,
                    minimum,
                );
                let lower = self.b.ins().select(below, minimum, converted);
                let above = self.b.ins().icmp(
                    if to.is_signed_int() {
                        IntCC::Sgt
                    } else {
                        IntCC::Ugt
                    },
                    lower,
                    maximum,
                );
                let clamped = self.b.ins().select(above, maximum, lower);
                self.b.ins().trunc(target, clamped)
            }
            _ => unreachable!("a float cast has a float operand or result"),
        }
    }

    /// Round the integer significand once, to nearest-even, before an exact
    /// power-of-two scaling. Splitting into two float additions double-rounds.
    fn wide_int_to_float(&mut self, value: Value, from: Ty, to: Ty) -> Value {
        use keel_ir::ConvertOp;
        let zero = self.int_const(0, IntTy::U128);
        let negative = self.b.ins().icmp(IntCC::Slt, value, zero);
        let magnitude = if from.is_signed_int() {
            let neg = self.b.ins().ineg(value);
            self.b.ins().select(negative, neg, value)
        } else {
            value
        };
        let sixtyfour = self.int_const(64, IntTy::U128);
        let high = self.b.ins().ushr(magnitude, sixtyfour);
        let high = self.b.ins().trunc(Type::I64, high);
        let low = self.b.ins().trunc(Type::I64, magnitude);
        let highzero = self.b.ins().iconst(Type::I64, 0);
        let has_high = self.b.ins().icmp(IntCC::Ne, high, highzero);
        let hc = self.b.ins().clz(high);
        let lc = self.b.ins().clz(low);
        let c128 = self.b.ins().iconst(Type::I64, 128);
        let c64 = self.b.ins().iconst(Type::I64, 64);
        let hlen = self.b.ins().isub(c128, hc);
        let llen = self.b.ins().isub(c64, lc);
        let length = self.b.ins().select(has_high, hlen, llen);
        let float = to.as_float().expect("float target");
        let precision = if float == flux_ty::FloatTy::F32 {
            24
        } else {
            53
        };
        let p = self.b.ins().iconst(Type::I64, precision);
        let large = self.b.ins().icmp(IntCC::Ugt, length, p);
        let difference = self.b.ins().isub(length, p);
        let shift = self.b.ins().select(large, difference, highzero);
        let shift128 = self.b.ins().uext(Type::I128, shift);
        let quotient = self.b.ins().ushr(magnitude, shift128);
        let one = self.int_const(1, IntTy::U128);
        let power = self.b.ins().shl(one, shift128);
        let mask = self.b.ins().isub(power, one);
        let remainder = self.b.ins().and(magnitude, mask);
        let previous = self.b.ins().isub(shift128, one);
        let half = self.b.ins().shl(one, previous);
        let above = self.b.ins().icmp(IntCC::Ugt, remainder, half);
        let tie = self.b.ins().icmp(IntCC::Eq, remainder, half);
        let odd = self.b.ins().and(quotient, one);
        let odd = self.b.ins().icmp(IntCC::Ne, odd, zero);
        let tie_odd = self.b.ins().and(tie, odd);
        let up = self.b.ins().or(above, tie_odd);
        let increment = self.b.ins().uext(Type::I128, up);
        let rounded = self.b.ins().iadd(quotient, increment);
        let rounded = self.b.ins().trunc(Type::I64, rounded);
        let target = keel_type(to).expect("float target");
        let rounded = self.b.ins().convert(ConvertOp::Uitofp, target, rounded);
        let bias = self
            .b
            .ins()
            .iconst(Type::I64, if precision == 24 { 127 } else { 1023 });
        let exponent = self.b.ins().iadd(shift, bias);
        let fraction = self.b.ins().iconst(Type::I64, precision - 1);
        let scale = self.b.ins().shl(exponent, fraction);
        let scale = if precision == 24 {
            self.b.ins().trunc(Type::I32, scale)
        } else {
            scale
        };
        let scale = self.b.ins().convert(ConvertOp::Bitcast, target, scale);
        let result = self.b.ins().fmul(rounded, scale);
        if from.is_signed_int() {
            let neg = self.b.ins().fneg(result);
            self.b.ins().select(negative, neg, result)
        } else {
            result
        }
    }

    /// Decode IEEE bits and truncate the exact significand, then clamp to the
    /// integer range. This also handles NaN and infinity without a backend
    /// float-to-i128 conversion or an unchecked native conversion helper.
    fn float_to_wide_int(&mut self, value: Value, from: Ty, to: Ty) -> Value {
        use keel_ir::ConvertOp;
        let single = from.as_float() == Some(flux_ty::FloatTy::F32);
        let raw = self.b.ins().convert(
            ConvertOp::Bitcast,
            if single { Type::I32 } else { Type::I64 },
            value,
        );
        let raw = if single {
            self.b.ins().uext(Type::I64, raw)
        } else {
            raw
        };
        let precision = if single { 23 } else { 52 };
        let exponent_mask = if single { 255 } else { 2047 };
        let sign_bit = self.b.ins().iconst(Type::I64, if single { 31 } else { 63 });
        let sign = self.b.ins().ushr(raw, sign_bit);
        let zero64 = self.b.ins().iconst(Type::I64, 0);
        let negative = self.b.ins().icmp(IntCC::Ne, sign, zero64);
        let fraction_mask = self.b.ins().iconst(Type::I64, (1i64 << precision) - 1);
        let fraction = self.b.ins().and(raw, fraction_mask);
        let precision_value = self.b.ins().iconst(Type::I64, precision);
        let encoded_exp = self.b.ins().ushr(raw, precision_value);
        let exp_mask = self.b.ins().iconst(Type::I64, exponent_mask);
        let encoded_exp = self.b.ins().and(encoded_exp, exp_mask);
        let exp_all = self.b.ins().icmp(IntCC::Eq, encoded_exp, exp_mask);
        let frac_nonzero = self.b.ins().icmp(IntCC::Ne, fraction, zero64);
        let nan = self.b.ins().and(exp_all, frac_nonzero);
        let bias = self
            .b
            .ins()
            .iconst(Type::I64, if single { 127 } else { 1023 });
        let exponent = self.b.ins().isub(encoded_exp, bias);
        let hidden = self.b.ins().iconst(Type::I64, 1i64 << precision);
        let significand = self.b.ins().or(fraction, hidden);
        let significand = self.b.ins().uext(Type::I128, significand);
        let shift = self.b.ins().isub(exponent, precision_value);
        let left = self.b.ins().icmp(IntCC::Sge, shift, zero64);
        let neg_shift = self.b.ins().ineg(shift);
        let left_shift = self.b.ins().uext(Type::I128, shift);
        let right_shift = self.b.ins().uext(Type::I128, neg_shift);
        let l = self.b.ins().shl(significand, left_shift);
        let r = self.b.ins().ushr(significand, right_shift);
        let magnitude = self.b.ins().select(left, l, r);
        let zero = self.int_const(0, IntTy::U128);
        let limit = self
            .b
            .ins()
            .iconst(Type::I64, if to.is_signed_int() { 127 } else { 128 });
        let overflow = self.b.ins().icmp(IntCC::Sge, exponent, limit);
        let mut result = if to.is_signed_int() {
            let negative_value = self.b.ins().ineg(magnitude);
            let signed = self.b.ins().select(negative, negative_value, magnitude);
            let min = self.int_const(1u128 << 127, IntTy::U128);
            let max = self.int_const((1u128 << 127) - 1, IntTy::U128);
            let bound = self.b.ins().select(negative, min, max);
            self.b.ins().select(overflow, bound, signed)
        } else {
            let max = self.int_const(u128::MAX, IntTy::U128);
            let clamped = self.b.ins().select(overflow, max, magnitude);
            self.b.ins().select(negative, zero, clamped)
        };
        let below_one = self.b.ins().icmp(IntCC::Slt, exponent, zero64);
        let zero_result = self.b.ins().or(below_one, nan);
        result = self.b.ins().select(zero_result, zero, result);
        result
    }

    fn binary(&mut self, op: BinOp, l: &Operand, r: &Operand) -> Option<Value> {
        let ty = self.body.operand_ty(l, self.sigs);
        let signed = ty.is_signed_int();
        if ty == Ty::UNIT {
            // `() == ()`: the only value of `()` equals itself.
            let equal = matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge);
            return Some(self.b.ins().iconst(Type::I8, i64::from(equal)));
        }
        if matches!(ty.kind(), TyKind::RawPtr(..)) && is_fat(self.sigs, ty) {
            let left = self.operand(l);
            let right = self.operand(r);
            let cc = match op {
                BinOp::Eq => IntCC::Eq,
                BinOp::Ne => IntCC::Ne,
                BinOp::Lt => IntCC::Ult,
                BinOp::Le => IntCC::Ule,
                BinOp::Gt => IntCC::Ugt,
                BinOp::Ge => IntCC::Uge,
                _ => unreachable!("typed pointer comparison"),
            };
            let address_eq = self.b.ins().icmp(IntCC::Eq, left[0], right[0]);
            let address_cmp = self.b.ins().icmp(cc, left[0], right[0]);
            let metadata_cmp = self.b.ins().icmp(cc, left[1], right[1]);
            return Some(self.b.ins().select(address_eq, metadata_cmp, address_cmp));
        }
        let a = self.scalar(l)?;
        let b = self.scalar(r)?;
        if matches!(ty.kind(), TyKind::RawPtr(..)) && matches!(op, BinOp::Add | BinOp::Sub) {
            let bytes = if op == BinOp::Sub {
                self.b.ins().ineg(b)
            } else {
                b
            };
            return Some(self.b.ins().ptradd(a, bytes));
        }
        if ty.as_float().is_some() {
            use keel_ir::FloatCC;
            return Some(match op {
                BinOp::Add => self.b.ins().fadd(a, b),
                BinOp::Sub => self.b.ins().fsub(a, b),
                BinOp::Mul => self.b.ins().fmul(a, b),
                BinOp::Div => self.b.ins().fdiv(a, b),
                BinOp::Eq => self.b.ins().fcmp(FloatCC::Eq, a, b),
                BinOp::Ne => self.b.ins().fcmp(FloatCC::Ne, a, b),
                BinOp::Lt => self.b.ins().fcmp(FloatCC::Lt, a, b),
                BinOp::Le => self.b.ins().fcmp(FloatCC::Le, a, b),
                BinOp::Gt => self.b.ins().fcmp(FloatCC::Gt, a, b),
                BinOp::Ge => self.b.ins().fcmp(FloatCC::Ge, a, b),
                BinOp::Rem => {
                    let scalar = keel_type(ty).expect("float scalar");
                    let callee = self.b.import_function(
                        if scalar == Type::F32 { "fmodf" } else { "fmod" },
                        Signature::new(&[scalar, scalar], &[scalar]),
                    );
                    let call = self.b.ins().call(callee, &[a, b]);
                    self.b.function().inst_results(call)[0]
                }
                _ => unreachable!("typed float operation"),
            });
        }
        let cmp = |signed_cc, unsigned_cc| if signed { signed_cc } else { unsigned_cc };
        Some(match op {
            BinOp::Add => self.b.ins().iadd(a, b),
            BinOp::Sub => self.b.ins().isub(a, b),
            BinOp::Mul => self.b.ins().imul(a, b),
            BinOp::Div if signed => self.b.ins().sdiv(a, b),
            BinOp::Div => self.b.ins().udiv(a, b),
            BinOp::Rem if signed => self.b.ins().srem(a, b),
            BinOp::Rem => self.b.ins().urem(a, b),
            BinOp::BitAnd => self.b.ins().and(a, b),
            BinOp::BitOr => self.b.ins().or(a, b),
            BinOp::BitXor => self.b.ins().xor(a, b),
            // keel takes shift amounts of any integer type, modulo the
            // shifted value's width, which is Rust's masking.
            BinOp::Shl => self.b.ins().shl(a, b),
            BinOp::Shr if signed => self.b.ins().sshr(a, b),
            BinOp::Shr => self.b.ins().ushr(a, b),
            BinOp::Eq => self.b.ins().icmp(IntCC::Eq, a, b),
            BinOp::Ne => self.b.ins().icmp(IntCC::Ne, a, b),
            BinOp::Lt => self.b.ins().icmp(cmp(IntCC::Slt, IntCC::Ult), a, b),
            BinOp::Le => self.b.ins().icmp(cmp(IntCC::Sle, IntCC::Ule), a, b),
            BinOp::Gt => self.b.ins().icmp(cmp(IntCC::Sgt, IntCC::Ugt), a, b),
            BinOp::Ge => self.b.ins().icmp(cmp(IntCC::Sge, IntCC::Uge), a, b),
        })
    }

    fn terminator(&mut self, kind: &TerminatorKind, offset: u32, block: flux_mir::BasicBlock) {
        self.unwind_action = match &self.cleanups {
            Some(cleanups) => cleanups.action(self.body, block),
            None => self.body.blocks[block].terminator.unwind,
        };
        match kind {
            TerminatorKind::Goto(target) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            TerminatorKind::Call {
                func,
                target: Some(target),
                ..
            } if self.makes_uninit(*func) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            TerminatorKind::SwitchInt {
                discr,
                targets,
                otherwise,
                variants,
            } => {
                let mut targets: Vec<(u128, flux_mir::BasicBlock)> = match *variants {
                    Some(strukt) => targets
                        .iter()
                        .map(|&(v, block)| (self.ctx.discriminant(strukt, v as u32), block))
                        .collect(),
                    None => targets.clone(),
                };
                let Some(value) = self.scalar(discr) else {
                    self.b.ins().jump(self.blocks[otherwise.index()], &[]);
                    return;
                };
                // One arm of an exhaustive match needs no test. The one with
                // the most cases saves the most; among equals, the last.
                let mut otherwise = *otherwise;
                let fallback = &self.body.blocks[otherwise];
                if matches!(fallback.terminator.kind, TerminatorKind::Unreachable)
                    && fallback.statements.is_empty()
                {
                    let arms: Vec<_> = (targets.iter())
                        .map(|&(_, block)| past_jumps(self.body, block))
                        .collect();
                    let cases = |arm| arms.iter().filter(|&&other| other == arm).count();
                    if let Some(&most) = arms.iter().max_by_key(|&&arm| cases(arm)) {
                        otherwise = most;
                        let mut arms = arms.iter();
                        targets.retain(|_| arms.next() != Some(&most));
                    }
                }
                // Option's and Result's discriminants are conditions already.
                let is_condition = variants.is_some_and(|strukt| {
                    let variants = &self.ctx.hir.items.structs[strukt].variants;
                    variants
                        .as_ref()
                        .is_some_and(|variants| variants.len() == 2)
                        && [0, 1].map(|v| self.ctx.discriminant(strukt, v)) == [0, 1]
                });
                let otherwise = self.blocks[otherwise.index()];
                match targets.as_slice() {
                    [] => {
                        self.b.ins().jump(otherwise, &[]);
                    }
                    [(0, zero)] => {
                        let zero = self.blocks[zero.index()];
                        self.b.ins().brif(value, otherwise, &[], zero, &[]);
                    }
                    [(1, one)] if is_condition => {
                        let one = self.blocks[one.index()];
                        self.b.ins().brif(value, one, &[], otherwise, &[]);
                    }
                    _ => {
                        let cases: Vec<(u128, Block)> = targets
                            .iter()
                            .map(|&(bits, block)| (bits, self.blocks[block.index()]))
                            .collect();
                        self.switch_bits(value, otherwise, &cases);
                    }
                }
            }
            TerminatorKind::Call {
                func,
                generic_args,
                args,
                dest,
                target,
            } if flux_mir::vtable::virtual_call(
                &self.ctx.hir.items,
                self.ctx.resolve_instance(Instance {
                    function: *func,
                    args: generic_args,
                }),
            )
            .is_some() =>
            {
                self.virtual_call(*func, generic_args, args, dest, *target);
            }
            TerminatorKind::Call {
                func,
                generic_args,
                args,
                dest,
                target,
            } => {
                let items = &self.ctx.hir.items;
                let offset = self.body.fn_spans.get(&block).copied().unwrap_or(offset);
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::BoxCallOnce) {
                    let trait_ = flux_ty::fn_trait(items, flux_ty::ClosureKind::FnOnce)
                        .expect("embedded FnOnce trait");
                    let method = items.traits[trait_]
                        .function(items, flux_intern::Symbol::intern("call_once"))
                        .expect("embedded FnOnce method");
                    self.virtual_call(
                        method,
                        Ty::list(&[generic_args[1], generic_args[0]]),
                        args,
                        dest,
                        *target,
                    );
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::PanicCatch) {
                    self.catch_unwind(args, dest, *target);
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::CallerLocation) {
                    let location = self.location_here(offset);
                    self.write(dest, &[location]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    }
                    return;
                }
                if matches!(
                    items.functions[*func].intrinsic,
                    Some(flux_hir::Intrinsic::Fmaf32 | flux_hir::Intrinsic::Fmaf64)
                ) {
                    let values: Vec<_> = args
                        .iter()
                        .map(|arg| self.scalar(arg).expect("float argument"))
                        .collect();
                    let result = self.b.ins().fma(values[0], values[1], values[2]);
                    self.write(dest, &[result]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if let Some(intrinsic) = items.functions[*func]
                    .intrinsic
                    .filter(|intrinsic| intrinsic.is_float_unary())
                {
                    let x = self.scalar(&args[0]).expect("a float argument");
                    let ins = self.b.ins();
                    let result = match intrinsic {
                        flux_hir::Intrinsic::FloatSqrt => ins.fsqrt(x),
                        flux_hir::Intrinsic::FloatAbs => ins.fabs(x),
                        flux_hir::Intrinsic::FloatFloor => ins.ffloor(x),
                        flux_hir::Intrinsic::FloatCeil => ins.fceil(x),
                        flux_hir::Intrinsic::FloatTrunc => ins.ftrunc(x),
                        _ => ins.fnearest(x),
                    };
                    self.write(dest, &[result]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if let Some(intrinsic) = items.functions[*func]
                    .intrinsic
                    .filter(|intrinsic| intrinsic.is_integer_bit_operation())
                {
                    let ty = keel_type(generic_args[0]).expect("an integer argument");
                    let x = self.scalar(&args[0]).expect("an integer argument");
                    let ins = self.b.ins();
                    let result = match intrinsic {
                        // A byte is its own reverse; keel's `bswap` needs two.
                        flux_hir::Intrinsic::Bswap if ty == Type::I8 => x,
                        flux_hir::Intrinsic::Bswap => ins.bswap(x),
                        flux_hir::Intrinsic::IsNonzero => {
                            let zero = ins.iconst(ty, 0);
                            self.b.ins().icmp(IntCC::Ne, x, zero)
                        }
                        // Counts come in the argument's type, and are `u32`s.
                        count => {
                            let n = match count {
                                flux_hir::Intrinsic::Ctlz => ins.clz(x),
                                flux_hir::Intrinsic::Cttz => ins.ctz(x),
                                _ => ins.popcnt(x),
                            };
                            match ty {
                                Type::I32 => n,
                                Type::I8 | Type::I16 => {
                                    self.b.ins().convert(ConvertOp::Uext, Type::I32, n)
                                }
                                _ => self.b.ins().convert(ConvertOp::Trunc, Type::I32, n),
                            }
                        }
                    };
                    self.write(dest, &[result]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func]
                    .intrinsic
                    .is_some_and(flux_hir::Intrinsic::is_x86)
                {
                    self.x86_intrinsic(*func, generic_args, args, dest, *target);
                    return;
                }
                if items.functions[*func]
                    .intrinsic
                    .is_some_and(flux_hir::Intrinsic::is_neon)
                {
                    self.neon_intrinsic(*func, generic_args, args, dest, *target);
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::ZeroedMaybeUninit)
                {
                    let (location, ty) = self.locate(dest);
                    if let Location::Memory(address) = location {
                        self.fill_memory(address, ty, 0);
                    } else {
                        let values = self.filled_leaves(ty, 0);
                        self.write(dest, &values);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if let Some(
                    intrinsic @ (flux_hir::Intrinsic::VaStart | flux_hir::Intrinsic::VaArg),
                ) = items.functions[*func].intrinsic
                {
                    let (_, ty) = self.locate(dest);
                    let values = if intrinsic == flux_hir::Intrinsic::VaStart {
                        let list = self.new_slot(ty);
                        self.b.ins().intrinsic(Intrinsic::VaStart, &[list]);
                        self.load(Location::Memory(list), ty)
                    } else {
                        let list = self.scalar(&args[0]).expect("va_list receiver");
                        let result = keel_type(ty).expect("C variadic arguments have scalar types");
                        smallvec![self.b.ins().va_arg(result, list)]
                    };
                    self.write(dest, &values);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if self.ctx.compares_bytes(*func) {
                    let args = [0, 1, 2].map(|i| self.scalar(&args[i]).expect("memcmp argument"));
                    let order = self.b.ins().intrinsic(Intrinsic::Memcmp, &args);
                    let order = self.b.function().first_result(order);
                    self.write(dest, &[order]);
                    self.b
                        .ins()
                        .jump(self.blocks[target.expect("memcmp returns").index()], &[]);
                    return;
                }
                if let Some(
                    intrinsic @ (flux_hir::Intrinsic::Copy
                    | flux_hir::Intrinsic::CopyNonoverlapping),
                ) = items.functions[*func].intrinsic
                {
                    let source = self.scalar(&args[0]).expect("copy source pointer");
                    let destination = self.scalar(&args[1]).expect("copy destination pointer");
                    let count = self.scalar(&args[2]).expect("copy count");
                    let size = self.ctx.layouts.of(generic_args[0]).size;
                    if size != 0 {
                        let stride = self.b.ins().iconst(Type::I64, size as i64);
                        let bytes = self.b.ins().imul(count, stride);
                        let operation = if intrinsic == flux_hir::Intrinsic::Copy {
                            Intrinsic::Memmove
                        } else {
                            Intrinsic::Memcpy
                        };
                        self.b
                            .ins()
                            .intrinsic(operation, &[destination, source, bytes]);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::WriteBytes) {
                    let size = self.ctx.layouts.of(generic_args[0]).size;
                    if size != 0 {
                        let destination = self.scalar(&args[0]).expect("fill destination pointer");
                        let byte = self.scalar(&args[1]).expect("fill byte");
                        let count = self.scalar(&args[2]).expect("fill count");
                        let stride = self.b.ins().iconst(Type::I64, size as i64);
                        let bytes = self.b.ins().imul(count, stride);
                        self.b
                            .ins()
                            .intrinsic(Intrinsic::Memset, &[destination, byte, bytes]);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::SpinLoop) {
                    let hint = keel_ir::InlineAsm::new(crate::SPIN_LOOP_TEMPLATE, "", &[])
                        .expect("valid spin-loop hint");
                    self.b.ins().inline_asm(hint, &[]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::BlackBox) {
                    let ty = generic_args[0];
                    let layout = self.ctx.layouts.of(ty);
                    let values = self.operand(&args[0]);
                    let result = if layout.size == 0 {
                        let barrier = keel_ir::InlineAsm::new("", "~{memory}", &[])
                            .expect("valid black box barrier");
                        self.b.ins().inline_asm(barrier, &[]);
                        values
                    } else {
                        // Pass the address to an opaque instruction and use
                        // the post-barrier value, including for aggregates.
                        let slot = self.aligned_slot(layout.size, layout.align);
                        self.store(slot, ty, &values);
                        let barrier = keel_ir::InlineAsm::new("", "r,~{memory}", &[])
                            .expect("valid black box barrier");
                        self.b.ins().inline_asm(barrier, &[slot]);
                        self.load(Location::Memory(slot), ty)
                    };
                    self.write(dest, &result);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::Transmute) {
                    let from = generic_args[0];
                    let to = generic_args[1];
                    let source = self.ctx.layouts.of(from);
                    let destination = self.ctx.layouts.of(to);
                    assert_eq!(source.size, destination.size, "validated transmute sizes");
                    let values = self.operand(&args[0]);
                    // An integer and a float of one size: a register move.
                    let int_float = |a: Ty, b: Ty| a.as_int().is_some() && b.as_float().is_some();
                    if int_float(from, to) || int_float(to, from) {
                        let target = keel_type(to).expect("a numeric scalar");
                        let value = self.b.ins().convert(ConvertOp::Bitcast, target, values[0]);
                        self.write(dest, &[value]);
                    } else {
                        let address =
                            self.aligned_slot(source.size, source.align.max(destination.align));
                        self.store(address, from, &values);
                        let values = self.load(Location::Memory(address), to);
                        self.write(dest, &values);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if let Some(
                    intrinsic @ (flux_hir::Intrinsic::ReadVolatile
                    | flux_hir::Intrinsic::WriteVolatile),
                ) = items.functions[*func].intrinsic
                {
                    let ty = generic_args[0];
                    let layout = self.ctx.layouts.of(ty);
                    let scalar = flux_mir::mono::volatile_scalar(self.sigs, ty).filter(|&scalar| {
                        let scalar_layout = self.ctx.layouts.of(scalar);
                        layout.size == scalar_layout.size && layout.align == scalar_layout.align
                    });
                    if scalar.is_none() && layout.size != 0 {
                        let slot = self.aligned_slot(layout.size, layout.align);
                        let address = self.operand(&args[0])[0];
                        let read = intrinsic == flux_hir::Intrinsic::ReadVolatile;
                        if !read {
                            let values = self.operand(&args[1]);
                            self.store(slot, ty, &values);
                        }
                        let (source, destination) = if read {
                            (address, slot)
                        } else {
                            (slot, address)
                        };
                        let mut offset = 0;
                        for (bytes, machine) in [
                            (8, Type::I64),
                            (4, Type::I32),
                            (2, Type::I16),
                            (1, Type::I8),
                        ] {
                            while offset + bytes <= layout.size {
                                let from = self.offset(source, offset);
                                let to = self.offset(destination, offset);
                                let mut load = self.chunk_flags(from, layout.align, offset, bytes);
                                let mut store = self.chunk_flags(to, layout.align, offset, bytes);
                                load.volatile = read;
                                store.volatile = !read;
                                let value = self.b.ins().load_with_flags(machine, from, load);
                                self.b.ins().store_with_flags(value, to, store);
                                offset += bytes;
                            }
                        }
                        if read {
                            let values = self.load(Location::Memory(slot), ty);
                            self.write(dest, &values);
                        }
                    } else if let Some(machine) = scalar.and_then(keel_type) {
                        let address = self.operand(&args[0])[0];
                        let mut flags = aligned(machine);
                        flags.volatile = true;
                        if intrinsic == flux_hir::Intrinsic::ReadVolatile {
                            let value = self.b.ins().load_with_flags(machine, address, flags);
                            let result = if is_memory(self.sigs, ty) {
                                let slot = self.aligned_slot(layout.size, layout.align);
                                self.b.ins().store_with_flags(value, slot, aligned(machine));
                                slot
                            } else {
                                value
                            };
                            self.write(dest, &[result]);
                        } else {
                            let mut value = self.operand(&args[1])[0];
                            if is_memory(self.sigs, ty) {
                                value =
                                    self.b
                                        .ins()
                                        .load_with_flags(machine, value, aligned(machine));
                            }
                            self.b.ins().store_with_flags(value, address, flags);
                        }
                    } else {
                        // Rust zero-sized volatile operations do not access memory.
                        self.write(dest, &[]);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::ReadUnaligned) {
                    let ty = generic_args[0];
                    let address = self.operand(&args[0])[0];
                    if let Some(scalar) = keel_type(ty)
                        && !is_fat(self.sigs, ty)
                    {
                        // No reference to the source is formed. Default flags
                        // promise alignment one and do not promise fault freedom.
                        let value = self.b.ins().load(scalar, address);
                        self.write(dest, &[value]);
                    } else if let Some(packed) = self.packed_vector(ty) {
                        let value = self.b.ins().load(packed, address);
                        let (Location::Memory(to), _) = self.locate(dest) else {
                            unreachable!("vectors live in memory")
                        };
                        let flags = address_flags(&self.address_align, to, packed);
                        self.b.ins().store_with_flags(value, to, flags);
                    } else {
                        // Copy raw storage before interpreting its represented
                        // fields. This preserves padding and pointer values and
                        // gives ordinary typed loads the alignment they require.
                        let layout = self.ctx.layouts.of(ty);
                        let slot = self.aligned_slot(layout.size, layout.align);
                        if layout.size != 0 {
                            let size = self.b.ins().iconst(Type::I64, layout.size as i64);
                            self.b
                                .ins()
                                .intrinsic(Intrinsic::Memcpy, &[slot, address, size]);
                        }
                        let values = self.load(Location::Memory(slot), ty);
                        self.write(dest, &values);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic.is_some()
                    && let Some((op, order, word)) =
                        flux_mir::mono::atomic_intrinsic(items.functions[*func].name.as_str())
                {
                    use keel_ir::{Ordering, RmwOp};
                    let ordering = match order {
                        "relaxed" => Ordering::Relaxed,
                        "acquire" => Ordering::Acquire,
                        "release" => Ordering::Release,
                        "acqrel" => Ordering::AcqRel,
                        "seqcst" => Ordering::SeqCst,
                        _ => unreachable!("validated atomic order"),
                    };
                    let values: Vec<_> = args.iter().map(|arg| self.operand(arg)[0]).collect();
                    let word = match word {
                        flux_mir::mono::AtomicWord::U8 => Type::I8,
                        flux_mir::mono::AtomicWord::U16 => Type::I16,
                        flux_mir::mono::AtomicWord::U32 => Type::I32,
                        flux_mir::mono::AtomicWord::Usize => Type::I64,
                        flux_mir::mono::AtomicWord::Ptr => Type::Ptr,
                    };
                    let value = match op {
                        "load" => Some(self.b.ins().atomic_load(word, ordering, values[0])),
                        "store" => {
                            self.b.ins().atomic_store(ordering, values[1], values[0]);
                            None
                        }
                        "add" | "sub" => Some(self.b.ins().atomic_rmw(
                            if op == "add" { RmwOp::Add } else { RmwOp::Sub },
                            ordering,
                            values[0],
                            values[1],
                        )),
                        "cas" => Some(
                            self.b
                                .ins()
                                .atomic_cas(
                                    ordering,
                                    ordering.cas_failure(),
                                    values[0],
                                    values[1],
                                    values[2],
                                )
                                .0,
                        ),
                        "fence" => {
                            self.b.ins().fence(ordering);
                            None
                        }
                        _ => unreachable!("validated atomic operation"),
                    };
                    if let Some(value) = value {
                        self.write(dest, &[value]);
                    }
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::PtrIsNull) {
                    let data = self.operand(&args[0])[0];
                    let address = self.b.ins().convert(ConvertOp::PtrToInt, Type::I64, data);
                    let zero = self.b.ins().iconst(Type::I64, 0);
                    let null = self.b.ins().icmp(IntCC::Eq, address, zero);
                    self.write(dest, &[null]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::PtrMetadataWord) {
                    let parts = self.operand(&args[0]);
                    let metadata = match self.sigs.metadata(generic_args[0]) {
                        flux_ty::Metadata::Thin => self.b.ins().iconst(Type::I64, 0),
                        flux_ty::Metadata::Length => parts[1],
                        flux_ty::Metadata::VTable => {
                            self.b
                                .ins()
                                .convert(ConvertOp::PtrToInt, Type::I64, parts[1])
                        }
                        flux_ty::Metadata::Generic(_) => {
                            unreachable!("monomorphized pointer metadata")
                        }
                    };
                    self.write(dest, &[metadata]);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::PtrWithMetadata) {
                    let data = self.scalar(&args[0]).expect("thin pointer argument");
                    let mut parts = self.operand(&args[1]);
                    parts[0] = data;
                    self.write(dest, &parts);
                    if let Some(target) = target {
                        self.b.ins().jump(self.blocks[target.index()], &[]);
                    } else {
                        self.b.ins().trap();
                    }
                    return;
                }
                // Of a trait object: through its vtable.
                if items.functions[*func]
                    .intrinsic
                    .is_some_and(|intrinsic| !intrinsic.is_coroutine())
                {
                    self.dyn_intrinsic(*func, args, dest, *target);
                    return;
                }
                if self.scan_activity.is_some()
                    && let Some(target) = *target
                    && string_membership::lower(
                        self,
                        Instance {
                            function: *func,
                            args: generic_args,
                        },
                        block,
                        args,
                        dest,
                        target,
                    )
                    .is_some()
                {
                    return;
                }
                let callee = self.callee(*func, generic_args);
                let resolved = self.ctx.resolve_instance(Instance {
                    function: *func,
                    args: generic_args,
                });
                let location = self
                    .ctx
                    .takes_location(resolved)
                    .then(|| self.location_here(offset));
                let ret = flux_solve::traits::instance_ty(
                    &self.ctx.hir.items,
                    &self.ctx.typed.sigs,
                    self.ctx.typed.sigs[*func].ret,
                    generic_args,
                );
                // The callee's own convention, as `callee` declared it:
                // the two Rust ones return different shapes.
                let convention = self.ctx.convention(resolved);
                let make = if convention.is_c() && items.functions[resolved.function].is_extern {
                    let source = self.ctx.normalized_signature(resolved);
                    let signature = c_signature(
                        self.sigs,
                        &self.ctx.layouts,
                        &source,
                        items.functions[resolved.function].is_variadic,
                        self.ctx.target,
                    );
                    if self.b.function().callee(callee).sig != signature {
                        let pointer = self.b.ins().symbol_addr(keel_ir::Symbol::Func(callee));
                        let sig = self.b.import_signature(signature);
                        Call::Indirect { sig, pointer }
                    } else {
                        Call::Direct { callee, location }
                    }
                } else {
                    Call::Direct { callee, location }
                };
                self.call_abi(convention, ret, args, dest, *target, make);
            }
            TerminatorKind::CallIndirect {
                callee,
                args,
                dest,
                target,
            } => {
                let ty = self.body.operand_ty(callee, self.sigs);
                let sig = ty
                    .fn_sig()
                    .expect("indirect calls are of function pointers");
                let is_c = sig.abi.is_c();
                let is_variadic = sig.is_variadic;
                let sig = FnSig {
                    params: sig.params().into(),
                    ret: sig.ret(),
                };
                let signature = if is_c {
                    c_signature(
                        self.sigs,
                        &self.ctx.layouts,
                        &sig,
                        is_variadic,
                        self.ctx.target,
                    )
                } else {
                    signature(self.sigs, &self.ctx.layouts, &sig, false, self.ctx.target)
                };
                let sig_ref = self.b.import_signature(signature);
                let pointer = self.scalar(callee).expect("function pointers are scalars");
                self.call_abi(
                    if is_c {
                        Convention::C
                    } else {
                        Convention::RustReified
                    },
                    sig.ret,
                    args,
                    dest,
                    *target,
                    Call::Indirect {
                        sig: sig_ref,
                        pointer,
                    },
                );
            }
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                target,
            } => {
                let target = self.blocks[target.index()];
                let Some(cond) = self.scalar(cond) else {
                    self.b.ins().jump(target, &[]);
                    return;
                };
                // `core`'s function for the check, as rustc's.
                let (lang, operands): (&str, Vec<&Operand>) = match msg {
                    AssertMessage::BoundsCheck { len, index } => {
                        ("panic_bounds_check", vec![index, len])
                    }
                    AssertMessage::DivisionByZero(_) => ("panic_const_div_by_zero", vec![]),
                    AssertMessage::RemainderByZero(_) => ("panic_const_rem_by_zero", vec![]),
                    AssertMessage::DivisionOverflow(..) => ("panic_const_div_overflow", vec![]),
                    AssertMessage::RemainderOverflow(..) => ("panic_const_rem_overflow", vec![]),
                };
                let lang_fn = self
                    .ctx
                    .hir
                    .items
                    .lang_fns
                    .get(&flux_intern::Symbol::intern(lang))
                    .copied();
                let panic = match lang_fn {
                    Some(_) => self.b.create_block(),
                    None => self.panic_block(),
                };
                if *expected {
                    self.b.ins().brif(cond, target, &[], panic, &[]);
                } else {
                    self.b.ins().brif(cond, panic, &[], target, &[]);
                }
                if let Some(function) = lang_fn {
                    self.b.switch_to_block(panic);
                    let mut values = Vec::new();
                    for operand in operands {
                        values.extend(self.operand(operand));
                    }
                    values.push(self.location_here(offset));
                    let callee = self.callee(function, Ty::list(&[]));
                    self.emit_call(
                        Call::Direct {
                            callee,
                            location: None,
                        },
                        &values,
                    );
                    self.b.ins().trap();
                }
            }
            TerminatorKind::Return => {
                let values = self.read(&Body::RETURN.into());
                let ret = self.body.locals[Body::RETURN].ty;
                match self.sret.clone() {
                    Some((pointer, _)) if self.convention.is_c() => {
                        self.store(pointer, ret, &values);
                        self.b.ins().return_(&[]);
                    }
                    Some((pointer, _)) if is_memory(self.sigs, ret) => {
                        self.copy(pointer, values[0], ret);
                        self.b.ins().return_(&[]);
                    }
                    Some((pointer, layout)) => {
                        for ((offset, ty), value) in layout.leaves().into_iter().zip(values) {
                            let address = self.offset(pointer, offset);
                            self.b.ins().store_with_flags(
                                value,
                                address,
                                address_flags(&self.address_align, address, ty),
                            );
                        }
                        self.b.ins().return_(&[]);
                    }
                    None if self.convention.is_c()
                        && abi::c_scalar(self.sigs, &self.ctx.layouts, ret).is_some() =>
                    {
                        let scalar = abi::c_scalar(self.sigs, &self.ctx.layouts, ret).unwrap();
                        let value = self.encode_c_scalar(&values, ret, scalar);
                        self.b.ins().return_(&[value]);
                    }
                    // A value with no size returns nothing.
                    None if is_memory(self.sigs, ret) => {
                        self.b.ins().return_(&[]);
                    }
                    None => {
                        self.b.ins().return_(&values);
                    }
                }
            }
            TerminatorKind::UnwindResume => self.resume_unwind(),
            TerminatorKind::UnwindTerminate => self.abort_unwind(),
            TerminatorKind::Unreachable => {
                self.b.ins().trap();
            }
            TerminatorKind::Drop { place, .. } => panic!(
                "unexpanded drop of {} in {:?} at bb{}",
                self.body.place_ty(place, self.sigs),
                self.body
                    .owner
                    .map(|owner| self.ctx.hir.items.functions[owner].name),
                block.index()
            ),
        }
    }
}

/// Flags for an access to a `ty` in memory laid out by a [`Layout`],
/// which places each scalar at its natural alignment, its size.
fn address_flags(alignments: &FxHashMap<Value, u64>, address: Value, ty: Type) -> MemoryFlags {
    let mut flags = aligned(ty);
    if let Some(&align) = alignments.get(&address) {
        flags.align = flags.align.min(align as u32);
    }
    flags
}

fn aligned(ty: Type) -> MemoryFlags {
    MemoryFlags {
        align: Layout::Scalar(ty).align() as u32,
        ..MemoryFlags::default()
    }
}

fn static_slice_metadata(sigs: &Signatures, pointer: Ty, stored: Ty) -> Option<u64> {
    let target = match pointer.kind() {
        TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => t,
        _ => return None,
    };
    if sigs.metadata(target) == flux_ty::Metadata::Length
        && let TyKind::Array(_, len) = sigs.structural_tail(stored).kind()
    {
        return len.as_usize();
    }
    None
}

#[cfg(test)]
mod partition_identity_tests {
    use super::*;
    use std::collections::BTreeSet;

    fn graph(source: &str) -> Hir {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add("/partition-identity/lib.rs", source);
        flux_hir::lower_sources(
            &mut db,
            &[flux_hir::SourceCrate {
                root,
                name: flux_intern::Symbol::intern("partition_test"),
                dependencies: Vec::new(),
            }],
        )
    }

    #[test]
    fn nested_link_types_share_subtrees_and_keep_distinct_names() {
        use super::mangle::cache_link_types;

        let hir = graph("fn main() {}");
        let hashes = [(hir.items.main_crate(), [7; 32])];
        let type_keys = super::mangle::TypeKeys::default();
        let symbols = Symbols::new(
            Naming {
                known_instances: None,
                type_keys: &type_keys,
                items: &hir.items,
                separate: true,
                program: false,
                queries: None,
                query_all_instances: false,
            },
            DefinitionKeys::new(&hir.items, &hashes),
        );
        let mut keys = FxHashMap::default();
        let mut shared = Ty::BOOL;
        for _ in 0..40 {
            shared = Ty::tuple(&[shared, shared]);
        }
        cache_link_types(shared, &symbols, &mut keys);
        assert_eq!(keys.len(), 41);
        let types = [
            Ty::tuple(&[shared, Ty::CHAR]),
            Ty::tuple(&[Ty::CHAR, shared]),
            Ty::array(shared, 2),
            Ty::array(shared, 3),
            Ty::slice(shared),
            Ty::new(TyKind::Ref(Mutability::Not, shared)),
            Ty::new(TyKind::Ref(Mutability::Mut, shared)),
            Ty::raw_ptr(Mutability::Not, shared),
            Ty::raw_ptr(Mutability::Mut, shared),
        ];
        for ty in types {
            cache_link_types(ty, &symbols, &mut keys);
        }
        assert_eq!(
            types
                .map(|ty| keys[&ty])
                .into_iter()
                .collect::<BTreeSet<_>>()
                .len(),
            types.len()
        );
    }

    #[test]
    fn local_closure_instances_survive_earlier_argument_edits() {
        let names = |before: &str| {
            let hir = graph(&format!(
                "fn apply<F: Fn(u32) -> u32>(f: F) -> u32 {{ f(3) }}\n\
                 fn main() {{ {before} let _ = apply(|x| x + 1); let _ = apply(|x| x + 2); }}"
            ));
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let typed = flux_mir::check_file(&hir);
            assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
            let lowered = lower_native_object(
                &hir,
                &typed,
                &mir,
                Compilation {
                    kind: OutputKind::Executable,
                    crate_hashes: &[(hir.items.main_crate(), [7; 32])],
                    imported: &[],
                    required_instances: &[],
                    required_functions: &[],
                    builtin_object: false,
                    defer_shared: false,
                },
                NativeDefinitions {
                    dependencies: &Default::default(),
                    specializations: None,
                    specialization_roots: None,
                    shared: SharedDefinitions::Compile,
                    edited: None,
                    visit_native: false,
                },
                crate::ObjectOptimization::Tier(crate::OptimizationTier::None),
                None,
            )
            .unwrap();
            let units = crate::Partition::with_separate_entry(
                &lowered,
                std::num::NonZeroUsize::new(4).unwrap(),
                crate::InlineCopies {
                    instructions: 0,
                    templates: false,
                    depth: 0,
                    spread: true,
                },
                "0",
            )
            .unwrap();
            assert_eq!(units.len(), 4);
            let entry = units.module(3);
            assert_eq!(entry.functions.len(), 1);
            assert_eq!(
                entry.functions[0].name,
                *lowered.rust_entry.as_ref().unwrap()
            );
            lowered
                .module
                .functions
                .iter()
                .filter(|f| f.name.contains("5apply"))
                .map(|f| f.name.clone())
                .collect::<BTreeSet<_>>()
        };
        let original = names("");
        assert_eq!(original.len(), 2, "{original:?}");
        assert_eq!(original, names("let _ = (7, 8);"));
    }

    #[test]
    fn native_edit_reuses_code_and_discovers_new_callees() {
        let compile = |expression: &str, edit: Option<NativeRootReuse<'_>>| {
            let hir = graph(&format!(
                "fn main() {{ let _ = selected(); }}\n\
                 fn selected() -> u64 {{ {expression:<16} }}\n\
                 fn alternate() -> u64 {{ 81 }}\n"
            ));
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let typed = flux_mir::check_file(&hir);
            assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
            let (function, _) = hir
                .items
                .functions
                .iter()
                .find(|(_, function)| function.name.as_str() == "selected")
                .unwrap();
            let hashes = [(hir.items.main_crate(), [7; 32])];
            let lowered = lower_native_object_with_ordinals(
                &hir,
                &typed,
                &mir,
                Compilation {
                    kind: OutputKind::Executable,
                    crate_hashes: &hashes,
                    imported: &[],
                    required_instances: &[],
                    required_functions: &[],
                    builtin_object: false,
                    defer_shared: false,
                },
                (
                    NativeDefinitions {
                        dependencies: &Default::default(),
                        specializations: None,
                        specialization_roots: None,
                        shared: SharedDefinitions::Compile,
                        edited: None,
                        visit_native: false,
                    },
                    None,
                    edit,
                ),
                crate::ObjectOptimization::Tier(crate::OptimizationTier::None),
                None,
            )
            .unwrap();
            (function, mir.bodies[function].clone(), lowered)
        };
        let revisions = ([1; 32], [2; 32]);
        let (function, old_body, mut before) = compile(
            "1",
            Some(NativeRootReuse {
                revisions,
                isolate: None,
                edit: None,
                code: None,
            }),
        );
        let count = std::num::NonZeroUsize::new(4).unwrap();
        let copies = crate::InlineCopies {
            instructions: 0,
            templates: false,
            depth: 0,
            spread: true,
        };
        let units = crate::Partition::with_separate_entry(&before, count, copies, "0").unwrap();
        assert_eq!(units.len(), count.get());
        assert_eq!(
            units.module(3).functions[0].name,
            *before.rust_entry.as_ref().unwrap()
        );
        let plan = units.into_plan();
        before.retain_partition(plan);
        let roots = before.take_native_roots().unwrap();
        let (_, _, mut edited) = compile(
            "2",
            Some(NativeRootReuse {
                revisions,
                isolate: None,
                edit: Some((&roots, function, &old_body)),
                code: Some(LibraryEdit {
                    previous: before.take_library_code().unwrap(),
                    function,
                    old_body: Box::new(old_body.clone()),
                }),
            }),
        );
        assert!(std::sync::Arc::ptr_eq(
            &roots.collection.as_ref().unwrap().collected,
            &edited
                .native_roots
                .as_ref()
                .unwrap()
                .collection
                .as_ref()
                .unwrap()
                .collected,
        ));
        assert_eq!(
            edited.module.to_string(),
            compile("2", None).2.module.to_string()
        );
        let edit = edited.take_partition_edit().unwrap();
        let reused = crate::Partition::after_edit(
            &edited.module,
            &edited.call_hints,
            count,
            copies,
            "0",
            edit,
            Some(2),
        )
        .unwrap();
        let fresh = compile("2", None).2;
        assert_eq!(
            reused.keys(),
            crate::Partition::with_separate_entry(&fresh, count, copies, "0")
                .unwrap()
                .keys()
        );
        // Even a full cache hit consumes the module on the ownership path.
        // A later edit must not start from its empty replacement.
        let plan = reused.into_plan();
        assert!(edited.can_retain_library_code());
        let module = edited.take_module_for_units();
        let _units = plan.move_modules(module, std::iter::empty());
        assert!(edited.take_library_code().is_none());

        let (_, _, changed) = compile(
            "alternate()",
            Some(NativeRootReuse {
                revisions,
                isolate: None,
                edit: Some((&roots, function, &old_body)),
                code: None,
            }),
        );
        assert!(
            changed
                .module
                .functions
                .iter()
                .any(|function| function.name.contains("alternate"))
        );
        assert_eq!(
            changed.module.to_string(),
            compile("alternate()", None).2.module.to_string()
        );
    }

    fn lower(source: &str, revision: u8, identity: SymbolIdentity) -> Module {
        lower_with_builtin_object(source, revision, identity, false)
    }

    fn lower_with_builtin_object(
        source: &str,
        revision: u8,
        identity: SymbolIdentity,
        builtin_object: bool,
    ) -> Module {
        let hir = graph(source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let own = hir.items.main_crate();
        let hashes: Vec<_> = hir
            .items
            .crates
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let id = flux_hir::CrateId(index as u32);
                (id, [if id == own { revision } else { 7 }; 32])
            })
            .collect();
        typed.sigs.type_ids.set_crate_hashes(&hashes);
        let (id, item) = hir
            .items
            .structs
            .iter()
            .find(|(_, item)| item.name.as_str() == "Own")
            .unwrap();
        let own_type = Ty::adt(id, item.name, &[]);
        let runtime_id = typed.sigs.type_ids.of(&hir.items, own_type).unwrap();
        let compilation = Compilation {
            kind: OutputKind::Executable,
            crate_hashes: &hashes,
            imported: &[],
            builtin_object,
            required_functions: &[],
            required_instances: &[],
            defer_shared: false,
        };
        let module = match identity {
            SymbolIdentity::Artifact => {
                lower_crate_with_requirements(&hir, &typed, &mir, compilation)
                    .unwrap()
                    .module
            }
            SymbolIdentity::Query => {
                lower_partitioned_crate(&hir, &typed, &mir, compilation, None)
                    .unwrap()
                    .module
            }
        };
        assert_eq!(
            runtime_id,
            typed.sigs.type_ids.of(&hir.items, own_type).unwrap(),
            "backend naming must not change runtime type IDs"
        );
        keel_ir::verify_module(&module).unwrap();
        module
    }

    const SOURCE: &str = "struct Own(u8); static NUMBER: u8 = 7; fn changed() -> u8 { 1 } fn untouched() -> u8 { 3 } fn identity<T>(x: T) -> T { x } fn main() { let value = identity(Own(NUMBER)); println!(\"{} {} {}\", changed(), untouched(), value.0); }";

    #[test]
    fn partitioned_symbols_survive_unrelated_edits_and_crate_revision_changes() {
        let before = lower(SOURCE, 1, SymbolIdentity::Query);
        let after = lower(
            &SOURCE.replace("-> u8 { 1 }", "-> u8 { 2 }"),
            2,
            SymbolIdentity::Query,
        );
        let names = |module: &Module| {
            module
                .functions
                .iter()
                .filter(|f| f.name.contains("__flux_query_definition_"))
                .map(|f| f.name.clone())
                .collect::<BTreeSet<_>>()
        };
        assert!(!names(&before).is_empty());
        assert_eq!(
            names(&before),
            names(&after),
            "body edits must not rename source-owned instances"
        );
        let all_names = |module: &Module| {
            module
                .functions
                .iter()
                .map(|f| f.name.clone())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            all_names(&before),
            all_names(&after),
            "whole-graph generic wrappers must use edit-stable source type arguments too"
        );
        let data = |module: &Module| {
            module
                .data
                .iter()
                .filter(|d| d.name.contains("__flux_query_definition_"))
                .map(|d| d.name.clone())
                .collect::<BTreeSet<_>>()
        };
        assert!(!data(&before).is_empty());
        assert_eq!(
            data(&before),
            data(&after),
            "body edits must not rename source statics"
        );
        let ordinary = lower(SOURCE, 1, SymbolIdentity::Artifact);
        let ordinary_names: BTreeSet<_> = ordinary.functions.iter().map(|f| &f.name).collect();
        assert!(
            names(&before)
                .iter()
                .all(|name| !ordinary_names.contains(name)),
            "query and artifact source names must occupy separate domains"
        );
    }

    #[test]
    fn partitioned_lowering_removes_whole_program_odr() {
        let ordinary = lower(SOURCE, 1, SymbolIdentity::Artifact);
        let partitioned = lower(SOURCE, 1, SymbolIdentity::Query);
        assert!(
            ordinary.functions.iter().any(|f| f.weak_odr),
            "test must reach a generic instance"
        );
        assert!(
            partitioned.functions.iter().all(|f| !f.weak_odr),
            "whole-program instances have one partition owner"
        );
        assert!(partitioned.data.iter().all(|d| !d.weak_odr));
    }

    #[test]
    fn external_builtin_object_names_and_odr_contracts_remain_unchanged() {
        let ordinary = lower_with_builtin_object(SOURCE, 1, SymbolIdentity::Artifact, true);
        let partitioned = lower_with_builtin_object(SOURCE, 1, SymbolIdentity::Query, true);
        let builtins = |module: &Module| {
            module
                .functions
                .iter()
                .filter(|f| !f.name.contains("partition_test"))
                .map(|f| f.name.clone())
                .collect::<BTreeSet<_>>()
        };
        assert!(!builtins(&ordinary).is_empty());
        assert_eq!(
            builtins(&ordinary),
            builtins(&partitioned),
            "external built-in object names must retain artifact identity"
        );
        assert!(
            partitioned.functions.iter().any(|f| f.weak_odr),
            "external object instances must retain ODR linkage"
        );
    }

    #[test]
    fn imported_object_symbols_keep_artifact_arguments_and_odr_linkage() {
        let mut db = flux_hir::SourceDb::new();
        let dependency = db.add(
            "/partition-identity/dep.rs",
            "pub fn imported<T>(x: T) -> T { x } pub fn value() -> u8 { 5 }",
        );
        let root = db.add("/partition-identity/main.rs", "struct Own(u8); fn main() { let x = dep::imported(Own(dep::value())); println!(\"{}\", x.0); }");
        let hir = flux_hir::lower_sources(
            &mut db,
            &[
                flux_hir::SourceCrate {
                    root: dependency,
                    name: flux_intern::Symbol::intern("dep"),
                    dependencies: Vec::new(),
                },
                flux_hir::SourceCrate {
                    root,
                    name: flux_intern::Symbol::intern("app"),
                    dependencies: vec![(flux_intern::Symbol::intern("dep"), 0)],
                },
            ],
        );
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let hashes: Vec<_> = hir
            .items
            .crates
            .iter()
            .enumerate()
            .map(|(index, _)| (flux_hir::CrateId(index as u32), [index as u8; 32]))
            .collect();
        let dep = flux_hir::CrateId(
            hir.items
                .crates
                .iter()
                .position(|c| c.name.as_str() == "dep")
                .unwrap() as u32,
        );
        let compilation = Compilation {
            kind: OutputKind::Executable,
            crate_hashes: &hashes,
            imported: &[dep],
            builtin_object: false,
            required_functions: &[],
            required_instances: &[],
            defer_shared: false,
        };
        let ordinary = lower_crate_with_requirements(&hir, &typed, &mir, compilation)
            .unwrap()
            .module;
        let partitioned = lower_partitioned_crate(&hir, &typed, &mir, compilation, None)
            .unwrap()
            .module;
        let names = |module: &Module| {
            module
                .functions
                .iter()
                .map(|f| &f.name)
                .chain(module.decls.iter().map(|f| &f.name))
                .filter(|name| name.starts_with("_ZN3dep"))
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        assert!(!names(&ordinary).is_empty());
        assert_eq!(names(&ordinary), names(&partitioned));
        assert!(
            partitioned
                .functions
                .iter()
                .filter(|f| f.name.starts_with("_ZN3dep"))
                .any(|f| f.weak_odr)
        );
        keel_ir::verify_module(&partitioned).unwrap();
    }
}

#[cfg(test)]
mod regression_tests {
    use super::*;

    fn compile_hir(
        source: &str,
        panic_strategy: flux_mir::PanicStrategy,
    ) -> (Hir, TypedFile, FileMir) {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add("/regression/main.rs", source);
        let hir = flux_hir::lower_sources(
            &mut db,
            &[flux_hir::SourceCrate {
                root,
                name: flux_intern::Symbol::intern("regtest"),
                dependencies: Vec::new(),
            }],
        );
        assert!(
            hir.diagnostics.is_empty(),
            "HIR errors: {:?}",
            hir.diagnostics
        );
        let typed = flux_mir::check_file(&hir);
        assert!(
            typed.diagnostics.is_empty(),
            "type errors: {:?}",
            typed.diagnostics
        );
        let mir = flux_mir::build_file_with_panic_strategy(&hir, &typed, panic_strategy);
        assert!(
            mir.diagnostics.is_empty(),
            "MIR errors: {:?}",
            mir.diagnostics
        );
        (hir, typed, mir)
    }

    #[test]
    fn virtual_call_with_custom_non_zst_allocator_preserves_abi() {
        let source = r#"
            use std::alloc::{AllocError, Allocator, Global, Layout};
            use std::ptr::NonNull;

            #[derive(Clone, Copy)]
            struct TagAlloc {
                tag: i32,
                bias: u8,
            }

            unsafe impl Allocator for TagAlloc {
                fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                    Global.allocate(layout)
                }
                unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                    unsafe { Global.deallocate(ptr, layout) }
                }
            }

            trait Reader {
                fn read(&self, extra: i64) -> i64;
            }

            struct Item(i64);

            impl Reader for Item {
                fn read(&self, extra: i64) -> i64 {
                    self.0 + extra
                }
            }

            fn inspect_custom_alloc_dyn_box(
                dyn_box: Box<dyn Reader, TagAlloc>,
                concrete_box: Box<Item, TagAlloc>,
            ) -> i64 {
                let _ = concrete_box;
                dyn_box.read(5)
            }

            fn main() {
                let a = Box::new_in(Item(10), TagAlloc { tag: 20, bias: 3 });
                let b = Box::new_in(Item(11), TagAlloc { tag: 21, bias: 4 });
                let dyn_box: Box<dyn Reader, TagAlloc> = a;
                let _ = inspect_custom_alloc_dyn_box(dyn_box, b);
            }
        "#;
        let (hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        let module = lower_module(&hir, &typed, &mir).expect("lowering succeeds");
        keel_ir::verify_module(&module).expect("verified Keel IR");

        let inspect_id = hir
            .items
            .functions
            .iter()
            .find_map(|(id, f)| (f.name.as_str() == "inspect_custom_alloc_dyn_box").then_some(id))
            .expect("inspect_custom_alloc_dyn_box function");
        let inspect_sig = &typed.sigs[inspect_id];
        let dyn_box_ty = inspect_sig.params[0];
        let concrete_box_ty = inspect_sig.params[1];

        // `Box<dyn Reader, TagAlloc>` has leaves `[Ptr, vtable, I32, U8]`:
        // vtable MUST be extracted from index 1, NOT `split_last()`, and the
        // remaining leaves MUST preserve `TagAlloc`'s scalar types (`i32`, `u8`).
        let (vtable_index, thin_types) =
            call::split_vtable_receiver(&typed.sigs, dyn_box_ty).expect("vtable leaf found");
        assert_eq!(vtable_index, 1);
        assert_eq!(thin_types.len(), 3);

        let layouts = Layouts::new(&hir.items, &typed.sigs, &mir.discriminants);
        let target = default_target();
        let virtual_sig = signature(
            &typed.sigs,
            &layouts,
            &FnSig {
                params: vec![Ty::tuple(&thin_types), Ty::int(IntTy::I64)].into(),
                ret: Ty::int(IntTy::I64),
            },
            false,
            target,
        );
        let concrete_sig = signature(
            &typed.sigs,
            &layouts,
            &FnSig {
                params: vec![concrete_box_ty, Ty::int(IntTy::I64)].into(),
                ret: Ty::int(IntTy::I64),
            },
            false,
            target,
        );
        assert_eq!(virtual_sig, concrete_sig);
        assert_eq!(
            virtual_sig.params,
            vec![
                AbiParam::new(Type::Ptr),
                AbiParam::new(Type::I32),
                AbiParam {
                    ext: ArgExt::Uext,
                    ..AbiParam::new(Type::I8)
                },
                AbiParam::new(Type::I64),
            ]
        );
    }

    #[test]
    fn track_caller_extern_c_omits_location_and_track_caller_main_verifies() {
        let source = r#"
            #[unsafe(no_mangle)]
            pub extern "C" fn c_hook(x: i32) -> i32 {
                x + 1
            }

            #[track_caller]
            fn main() {
                let loc = core::panic::Location::caller();
                let f: extern "C" fn(i32) -> i32 = c_hook;
                let _ = c_hook(loc.line() as i32) + f(2);
            }
        "#;
        let (mut hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        // Defensively force `track_caller = true` on `extern "C" fn c_hook` to
        // verify codegen never appends a hidden `Type::Ptr` to C symbols.
        let c_hook_id = hir
            .items
            .functions
            .iter()
            .find_map(|(id, f)| (f.name.as_str() == "c_hook").then_some(id))
            .expect("c_hook in HIR");
        hir.items.functions[c_hook_id].track_caller = true;
        let module = lower_module(&hir, &typed, &mir).expect("lowering succeeds");
        keel_ir::verify_module(&module).expect("verified Keel IR");

        let c_hook = module
            .functions
            .iter()
            .find(|f| f.name == "c_hook")
            .expect("c_hook present");
        assert_eq!(
            c_hook.sig.params,
            vec![AbiParam::new(Type::I32)],
            "extern \"C\" #[track_caller] must not append a hidden location pointer"
        );
        // No duplicate reify wrapper should be emitted for extern "C".
        assert!(
            !module
                .functions
                .iter()
                .any(|f| f.name.starts_with("c_hook.")),
            "extern \"C\" must not emit a reify wrapper"
        );
        // Entry point `main` must pass a location pointer to `#[track_caller] fn main`.
        let entry = module
            .functions
            .iter()
            .find(|f| f.name == "main")
            .expect("C entry point present");
        let rust_main = entry
            .callees()
            .find(|(_, decl)| decl.name.contains("regtest") && decl.name.contains("main"))
            .expect("entry point calls Rust main");
        assert_eq!(rust_main.1.sig.params, vec![AbiParam::new(Type::Ptr)]);
    }

    #[test]
    fn track_caller_main_with_result_uses_pointer_wrapper() {
        let source = r#"
            #[track_caller]
            fn main() -> Result<(), i32> {
                let _ = core::panic::Location::caller().line();
                Ok(())
            }
        "#;
        let (hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        let module = lower_module(&hir, &typed, &mir).expect("lowering succeeds");
        keel_ir::verify_module(&module).expect("verified Keel IR");

        let entry = module
            .functions
            .iter()
            .find(|f| f.name == "main")
            .expect("C entry point present");
        assert!(
            entry
                .callees()
                .any(|(_, decl)| decl.name.ends_with(".__flux_reify")),
            "main_runner must receive the pointer wrapper of #[track_caller] main"
        );
    }

    #[test]
    fn variadic_indirect_c_call_rejects_aggregates_and_lowers_under_unwind() {
        let aggregate_source = r#"
            #[repr(C)]
            struct Pair {
                a: i32,
                b: i32,
            }

            fn call_it(f: unsafe extern "C" fn(i32, ...) -> i32, p: Pair) -> i32 {
                let _ = p;
                unsafe { f(1, 2i32) }
            }

            fn main() {
                let f: fn(unsafe extern "C" fn(i32, ...) -> i32, Pair) -> i32 = call_it;
                let _ = f;
            }
        "#;
        let (hir, typed, mut mir) = compile_hir(aggregate_source, flux_mir::PanicStrategy::Abort);
        let call_it_id = hir
            .items
            .functions
            .iter()
            .find_map(|(id, f)| (f.name.as_str() == "call_it").then_some(id))
            .expect("call_it function");
        // Rewrite the MIR `CallIndirect` variadic arg to pass `p: Pair` to
        // verify `check_c_abi` catches variadic aggregates on indirect calls.
        let body = mir.bodies.get_mut(call_it_id).expect("call_it MIR body");
        let pair_local = Local::from_raw(2);
        for block in body.blocks.values_mut() {
            if let TerminatorKind::CallIndirect { args, .. } = &mut block.terminator.kind {
                args[1] = Operand::Move(pair_local.into());
            }
        }
        let errors = lower_module(&hir, &typed, &mir).expect_err("must reject variadic aggregate");
        assert!(
            errors
                .iter()
                .any(|d| d.message.contains("C ABI is not supported yet")),
            "{errors:?}"
        );

        let unwind_source = r#"
            struct Guard(i32);
            impl Drop for Guard {
                fn drop(&mut self) {
                    let _ = self.0;
                }
            }

            fn call_varargs(f: unsafe extern "C-unwind" fn(i32, ...) -> i32) -> i32 {
                let _guard = Guard(1);
                unsafe { f(1, 2i32, 3i64) }
            }

            fn main() {
                let f: fn(unsafe extern "C-unwind" fn(i32, ...) -> i32) -> i32 = call_varargs;
                let _ = f;
            }
        "#;
        let (hir, typed, mir) = compile_hir(unwind_source, flux_mir::PanicStrategy::Unwind);
        let module = lower_module(&hir, &typed, &mir)
            .expect("variadic indirect call under unwind must not ICE");
        keel_ir::verify_module(&module).expect("verified unwind IR with variadic indirect thunk");
        let expected_params = vec![
            AbiParam::new(Type::I32),
            AbiParam::new(Type::I32),
            AbiParam::new(Type::I64),
            AbiParam::new(Type::Ptr),
        ];
        let thunk = module
            .functions
            .iter()
            .find(|f| {
                f.name.starts_with("__flux_unwind_indirect_") && f.sig.params == expected_params
            })
            .expect("variadic unwind indirect thunk emitted");
        assert!(!thunk.sig.variadic, "thunk signature must be non-variadic");
    }

    #[test]
    fn target_controls_c_abi_classification_independently_of_host() {
        let source = r#"
            #[repr(C)]
            union Word {
                i: i32,
                f: f32,
            }

            unsafe extern "C" {
                fn inspect_word(w: Word) -> i32;
            }

            fn main() {
                let _ = unsafe { inspect_word(Word { i: 7 }) };
            }
        "#;
        let (hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        let arm64 = lower_inner(
            &hir,
            &typed,
            &mir,
            LowerOptions {
                target: Target::Aarch64AppleDarwin,
                ..LowerOptions::default()
            },
        );
        assert!(
            arm64.is_ok(),
            "AArch64 admits #[repr(C)] union: {:?}",
            arm64.err()
        );
        keel_ir::verify_module(&arm64.unwrap().module).unwrap();

        let x86 = lower_inner(
            &hir,
            &typed,
            &mir,
            LowerOptions {
                target: Target::X86_64LinuxGnu,
                ..LowerOptions::default()
            },
        );
        assert!(
            x86.is_err(),
            "x86-64 rejects #[repr(C)] union regardless of host architecture"
        );
    }

    #[test]
    fn a_named_buffer_borrowed_after_construction_receives_the_result_directly() {
        let source = r#"
            #[inline(never)]
            fn make() -> [u8; 24] { [1; 24] }
            #[inline(never)]
            fn consume(buf: &mut [u8; 24]) { buf[0] = 3; }
            fn fresh() {
                let mut buf = make();
                consume(&mut buf);
            }
            fn main() { fresh(); }
        "#;
        let (hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        let module = lower_inner(&hir, &typed, &mir, LowerOptions::default())
            .unwrap()
            .module;
        keel_ir::verify_module(&module).unwrap();
        let f = module
            .functions
            .iter()
            .find(|f| f.name.contains("fresh"))
            .unwrap();
        let pointers: Vec<_> = f
            .layout_insts()
            .filter_map(|(_, i)| match f.inst_data(i) {
                keel_ir::InstData::Call { args, .. } => Some(f.resolve(args[0])),
                _ => None,
            })
            .collect();
        assert_eq!(pointers.len(), 2, "{module}");
        assert_eq!(pointers[0], pointers[1], "{module}");
    }

    #[test]
    fn references_to_memory_that_nothing_else_reaches_are_restricted() {
        let source = r#"
            use std::cell::Cell;
            use std::marker::PhantomPinned;

            struct Pinned {
                value: u64,
                _pin: PhantomPinned,
            }

            #[allow(clippy::too_many_arguments)]
            fn mixed(
                number: u64,
                unique: &mut u64,
                shared: &u64,
                cell: &Cell<u64>,
                pinned: &mut Pinned,
                raw: *mut u64,
                slice: &mut [u64],
                last: &u64,
            ) -> [u64; 40] {
                *unique += number + *shared + *last;
                cell.set(*unique);
                pinned.value += 1;
                unsafe { *raw += 1 };
                slice[0] += 1;
                [*unique; 40]
            }

            fn main() {
                let (mut unique, mut raw) = (1, 2);
                let mut pinned = Pinned { value: 3, _pin: PhantomPinned };
                let cell = Cell::new(4);
                mixed(5, &mut unique, &6, &cell, &mut pinned, &mut raw, &mut [7], &8);
            }
        "#;
        let (hir, typed, mir) = compile_hir(source, flux_mir::PanicStrategy::Abort);
        let restricted = |optimization| {
            let options = LowerOptions {
                optimization,
                ..LowerOptions::default()
            };
            let module = lower_inner(&hir, &typed, &mir, options).unwrap().module;
            let mut mixed = module.functions.iter().filter(|f| f.name.contains("mixed"));
            let function = mixed.next().expect("the function is lowered");
            assert!(mixed.next().is_none());
            function.restrict_params.clone()
        };
        let full = crate::ObjectOptimization::Tier(crate::OptimizationTier::Full);
        // The result pointer comes first, and the slice takes two parameters.
        assert_eq!(restricted(Some(full)), [2, 3, 7, 9]);
        assert!(restricted(None).is_empty());
    }

    #[test]
    fn declare_instance_does_not_duplicate_pointer_wrapper_decl() {
        let mut db = flux_hir::SourceDb::new();
        let dep = db.add(
            "/decl-dedup/dep.rs",
            "#[track_caller] pub fn tracked() -> u32 { core::panic::Location::caller().line() }",
        );
        let root = db.add(
            "/decl-dedup/main.rs",
            "fn main() { let f: fn() -> u32 = dep::tracked; let _ = dep::tracked() + f(); }",
        );
        let hir = flux_hir::lower_sources(
            &mut db,
            &[
                flux_hir::SourceCrate {
                    root: dep,
                    name: flux_intern::Symbol::intern("dep"),
                    dependencies: Vec::new(),
                },
                flux_hir::SourceCrate {
                    root,
                    name: flux_intern::Symbol::intern("app"),
                    dependencies: vec![(flux_intern::Symbol::intern("dep"), 0)],
                },
            ],
        );
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let hashes: Vec<_> = hir
            .items
            .crates
            .iter()
            .enumerate()
            .map(|(index, _)| (flux_hir::CrateId(index as u32), [index as u8; 32]))
            .collect();
        let dep_crate = flux_hir::CrateId(
            hir.items
                .crates
                .iter()
                .position(|c| c.name.as_str() == "dep")
                .unwrap() as u32,
        );
        let compilation = Compilation {
            kind: OutputKind::Executable,
            crate_hashes: &hashes,
            imported: &[dep_crate],
            builtin_object: false,
            required_functions: &[],
            required_instances: &[],
            defer_shared: false,
        };
        let module = lower_crate(&hir, &typed, &mir, compilation).expect("lowering succeeds");
        keel_ir::verify_module(&module).expect("verified module");
        let mut seen = FxHashSet::default();
        for decl in &module.decls {
            assert!(
                seen.insert(decl.name.as_str()),
                "duplicate FuncDecl emitted for {}",
                decl.name
            );
        }
    }
}
