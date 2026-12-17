//! Monomorphization: the instances of functions a program needs, each
//! a function with its generic arguments, and their bodies with those
//! arguments substituted.
//!
//! A generic function's MIR is built and checked once, in terms of its
//! parameters; code is generated once per instance. The instances are
//! found from the functions that are not generic, through their calls
//! and the `Drop` impls their drops run, as rustc's collector does, so a
//! generic function nothing calls has none.
//!
//! A drop of a value is expanded here, once its type is known, into its
//! *drop glue*: calls of `Drop::drop` for each part of it whose type has
//! a `Drop` impl, the outer before the inner and fields in order, and
//! for an enum, of the variant it holds.
//! The glue of a type that makes more than [`INLINE_DROP_CALLS`] calls is
//! in the instance of `core::ptr::drop_in_place` for it, which every drop of
//! the type calls.

mod ahead;
pub mod graph;
mod unwind;

use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};

use flux_hir::flib::{Encode, Encoder, Error};
use flux_hir::{Diagnostic, FunctionId, Hir, ItemTree, StructId};
use flux_intern::Symbol;
pub use flux_ty::Instance;
use flux_ty::{GenericArgs, Mutability, Signatures, Ty, TyKind};

use graph::{ABSENT, Graph, Replay, Replayed};

use crate::{
    AssertMessage, BasicBlock, BasicBlockData, Body, Constant, FileMir, Local, LocalDecl,
    LocalKind, Operand, Place, Rvalue, Statement, StatementKind, Terminator, TerminatorKind,
};

/// rustc's `recursion_limit`: how often a chain of instances, each found in
/// the one before, may come back to one function.
const RECURSION_LIMIT: usize = 128;

/// How the collection reached an instance.
#[derive(Clone, Copy)]
struct Chain {
    length: u32,
    /// The index of the instance it was found in, or [`ABSENT`] for a root.
    caller: u32,
}

/// The instances found so far. Each instance that something uses has a
/// number, its node: the last build's graph has the first ones.
struct Found<'a> {
    hir: &'a Hir,
    replay: Option<Replay<'a>>,
    replayed: Replayed,
    /// In the order they were reached.
    instances: Vec<Instance>,
    chains: Vec<Chain>,
    /// The node of each instance.
    nodes: Vec<u32>,
    /// Whether the last build found what each instance uses.
    known: Vec<bool>,
    /// The index of each node in `instances`, or [`ABSENT`].
    places: Vec<u32>,
    /// Whether each node's address is taken.
    reified: Vec<bool>,
    /// The nodes that the graph of the last build lacks.
    added: FxHashMap<Instance, u32>,
}

impl<'a> Found<'a> {
    fn new(hir: &'a Hir, replay: Option<Replay<'a>>) -> Self {
        let graph = replay.and_then(|replay| replay.graph);
        let nodes = graph.map_or(0, |graph| graph.nodes.len());
        Found {
            hir,
            replay,
            replayed: Replayed::new(graph),
            instances: Vec::with_capacity(nodes),
            chains: Vec::with_capacity(nodes),
            nodes: Vec::with_capacity(nodes),
            known: Vec::with_capacity(nodes),
            places: vec![ABSENT; nodes],
            reified: vec![false; nodes],
            added: FxHashMap::default(),
        }
    }

    fn graph(&self) -> Option<&'a Graph> {
        self.replay?.graph.map(|graph| &**graph)
    }

    fn node(&mut self, instance: Instance) -> u32 {
        if let Some(&node) = self.graph().and_then(|graph| graph.index.get(&instance)) {
            return node;
        }
        let next = self.places.len() as u32;
        let node = *self.added.entry(instance).or_insert(next);
        if node == next {
            self.places.push(ABSENT);
            self.reified.push(false);
            if self.replay.is_some() {
                self.replayed.add(instance);
            }
        }
        node
    }

    fn root(&mut self, instance: Instance) {
        let node = self.node(instance);
        if self.places[node as usize] == ABSENT {
            let chain = Chain {
                length: 0,
                caller: ABSENT,
            };
            self.push(node, instance, chain);
        }
    }

    fn push(&mut self, node: u32, instance: Instance, chain: Chain) {
        self.places[node as usize] = self.instances.len() as u32;
        self.instances.push(instance);
        self.chains.push(chain);
        self.nodes.push(node);
        self.known.push(false);
    }

    fn reify(&mut self, instance: Instance) {
        let node = self.node(instance);
        self.reified[node as usize] = true;
    }

    /// Adds the instance `callee` of `node`, found in the instance at index
    /// `caller`, unless it is known. Returns whether the chain stays within
    /// the recursion limit.
    fn reach(&mut self, caller: usize, node: u32, callee: Instance) -> bool {
        if self.places[node as usize] != ABSENT {
            return true;
        }
        let length = self.chains[caller].length + 1;
        let caller = caller as u32;
        if length as usize > RECURSION_LIMIT {
            let callers = std::iter::successors(Some(caller), |&index| {
                Some(self.chains[index as usize].caller).filter(|&caller| caller != ABSENT)
            });
            if callers
                .filter(|&index| self.instances[index as usize].function == callee.function)
                .count()
                > RECURSION_LIMIT
            {
                return false;
            }
        }
        self.push(node, callee, Chain { length, caller });
        true
    }

    /// What the last build found in the instance at `index`, if its body is
    /// unchanged.
    fn last_uses(&self, index: usize) -> Option<&'a [u32]> {
        let replay = self.replay?;
        let node = self.nodes[index];
        let graph = replay
            .graph
            .filter(|graph| (node as usize) < graph.nodes.len())?;
        graph.uses(node, (replay.body)(self.instances[index].function))
    }

    /// Adds the `uses` of the instance at `index`, which the last build
    /// found. Returns whether every chain stays within the recursion limit.
    fn merge_known(&mut self, index: usize, uses: &[u32]) -> bool {
        let graph = self.graph().expect("only a graph has known uses");
        self.known[index] = uses.iter().all(|&target| {
            let node = target & !graph::REIFIED;
            if target & graph::REIFIED != 0 {
                self.reified[node as usize] = true;
                return true;
            }
            self.reach(index, node, graph.nodes[node as usize])
        });
        self.known[index]
    }

    /// Adds what a scan of the instance at `index` found.
    fn merge(&mut self, index: usize, uses: Uses) -> Result<(), Diagnostic> {
        let mut targets = Vec::with_capacity(match self.replay {
            Some(_) => uses.found.len(),
            None => 0,
        });
        for used in uses.found {
            let target = match used {
                Use::Reified(instance) => {
                    let node = self.node(instance);
                    self.reified[node as usize] = true;
                    node | graph::REIFIED
                }
                Use::Reached(callee, range) => {
                    let node = self.node(callee);
                    if !self.reach(index, node, callee) {
                        let message = format!(
                            "reached the recursion limit while instantiating `{}`",
                            instance_name(self.hir, callee)
                        );
                        let mut d = Diagnostic::new(range, message);
                        d.file = uses.file;
                        return Err(d);
                    }
                    node
                }
            };
            if self.replay.is_some() {
                targets.push(target);
            }
        }
        if let Some(error) = uses.error {
            return Err(error);
        }
        if let Some(replay) = self.replay {
            let body = (replay.body)(self.instances[index].function);
            self.replayed
                .scanned(self.nodes[index], body, targets.into_iter());
        }
        Ok(())
    }

    fn finish(
        self,
        const_values: FxHashMap<flux_ty::ConstInstance, crate::eval::Value>,
    ) -> Collected {
        let graph = self.graph();
        let known = graph.map_or(0, |graph| graph.nodes.len());
        let mut added = vec![None; self.places.len() - known];
        for (instance, node) in self.added {
            added[node as usize - known] = Some(instance);
        }
        let mut reified = Vec::new();
        let mut taken = FxHashSet::default();
        for (node, _) in self.reified.iter().enumerate().filter(|(_, taken)| **taken) {
            reified.push(node as u32);
            taken.insert(match node.checked_sub(known) {
                Some(index) => added[index].expect("every added node has an instance"),
                None => graph.expect("a node of the graph").nodes[node],
            });
        }
        let replayed = self.replay.map(|_| {
            let mut replayed = self.replayed;
            replayed.nodes = self.nodes;
            replayed.known = self.known;
            replayed.reified = reified;
            replayed
        });
        Collected {
            instances: self.instances,
            reified: taken,
            const_values,
            replayed,
        }
    }
}

/// The owning call uses an ordinary sized helper, or the object's owning slot.
fn box_call_once(items: &ItemTree, args: GenericArgs) -> Instance {
    let [tuple, payload] = *args else {
        unreachable!("boxed call arguments")
    };
    if payload.is_dyn() {
        let trait_ =
            flux_ty::fn_trait(items, flux_ty::ClosureKind::FnOnce).expect("embedded FnOnce trait");
        let function = items.traits[trait_]
            .function(items, Symbol::intern("call_once"))
            .expect("embedded FnOnce method");
        Instance {
            function,
            args: Ty::list(&[payload, tuple]),
        }
    } else {
        Instance {
            function: items.lang_fns[&Symbol::intern("box_call_once")],
            args,
        }
    }
}

/// Public immediate wrappers remain ordinary functions, including when reified.
/// Check each collected specialization rather than relying on a direct call edge.
fn neon_immediate_error(items: &ItemTree, instance: Instance) -> Option<&'static str> {
    let function = &items.functions[instance.function];
    if function.intrinsic == Some(flux_hir::Intrinsic::CoroutineAwait) {
        return Some("await reached code generation outside an async state machine");
    }
    if !items.is_core(function.loc.module) {
        return None;
    }
    let module = &items.modules[function.loc.module];
    let module_name = module.name.as_str();
    if module_name != "aarch64"
        && !(matches!(
            module_name,
            "neon_convert"
                | "neon_extended"
                | "neon_f32"
                | "neon_f64"
                | "neon_integer"
                | "neon_lanes"
                | "neon_memory"
                | "neon_multiply"
                | "neon_shift"
        ) && module
            .parent
            .is_some_and(|parent| items.modules[parent].name.as_str() == "aarch64"))
    {
        return None;
    }
    let valid_immediate = |index: usize, lower, upper| {
        matches!(instance.args.get(index).map(|ty| ty.kind()), Some(TyKind::Value(value))
            if (lower..upper).contains(&value.bits()))
    };
    if module_name == "neon_lanes"
        && let Some((first, second)) = neon_lane_transfer_bounds(function.name.as_str())
    {
        return (!valid_immediate(0, 0, first)
            || second.is_some_and(|upper| !valid_immediate(1, 0, upper)))
        .then_some("lane index out of range");
    }
    if module_name == "neon_shift" {
        let (lower, upper) = neon_shift_bounds(function.name.as_str())?;
        return (!valid_immediate(0, lower, upper)).then_some("shift amount out of range");
    }
    if module_name == "neon_convert" {
        let (_, types) = function.name.as_str().split_once("_n_")?;
        let (dst, src) = types.split_once('_')?;
        let integer = if dst.starts_with('f') { src } else { dst };
        let width = integer.get(1..)?.parse::<u128>().ok()?;
        return (!valid_immediate(0, 1, width + 1)).then_some("conversion scale out of range");
    }
    if module_name == "neon_extended" {
        let (operation, _) = function.name.as_str().rsplit_once('_')?;
        if operation == "vxarq" {
            return (!valid_immediate(0, 0, 64)).then_some("rotation amount out of range");
        }
        let vector_bits = if operation.contains("_laneq") {
            128
        } else if operation.contains("_lane") {
            64
        } else {
            return None;
        };
        let lane_bits = if operation.starts_with("vdot") {
            32
        } else {
            16
        };
        return (!valid_immediate(0, 0, vector_bits / lane_bits))
            .then_some("lane index out of range");
    }
    if module_name == "neon_multiply" {
        let (operation, lane) = function.name.as_str().rsplit_once('_')?;
        let vector_bits = if operation.ends_with("_laneq") {
            128
        } else if operation.ends_with("_lane") {
            64
        } else {
            return None;
        };
        let lane_bits = lane.get(1..)?.parse::<u128>().ok()?;
        return (!valid_immediate(0, 0, vector_bits / lane_bits))
            .then_some("lane index out of range");
    }
    let (lower, upper, message) = match function.name.as_str() {
        "vsetq_lane_u64" | "vfmaq_laneq_f64" | "vld1q_lane_f64" | "vst1q_lane_f64"
        | "vgetq_lane_f64" | "vgetq_lane_s64" => (0, 2, "lane index out of range"),
        "vshll_n_u16" => (0, 17, "shift amount out of range: expected 0..=16"),
        "vshr_n_u32" => (1, 33, "shift amount out of range: expected 1..=32"),
        "vshrq_n_u32" => (1, 33, "shift amount out of range: expected 1..=32"),
        "vshlq_n_u16" => (0, 16, "shift amount out of range: expected 0..=15"),
        "vshrq_n_u16" => (1, 17, "shift amount out of range: expected 1..=16"),
        "vgetq_lane_u32" | "vgetq_lane_f32" | "vdupq_laneq_f32" | "vmuls_laneq_f32"
        | "vsetq_lane_f32" | "vsetq_lane_u32" | "vextq_f32" | "vfmaq_laneq_f32"
        | "vld1q_lane_f32" | "vst1q_lane_f32" | "vget_lane_s16" | "vget_lane_u16" => {
            (0, 4, "lane index out of range")
        }
        "vget_lane_u32" | "vget_lane_f32" | "vdupq_lane_f32" | "vmul_lane_f32"
        | "vfmaq_lane_f32" | "vmlaq_lane_f32" => (0, 2, "lane index out of range"),
        "vshlq_n_u32" => (0, 32, "shift amount out of range: expected 0..=31"),
        "vshrq_n_u8" | "vsriq_n_u8" => (1, 9, "shift amount out of range: expected 1..=8"),
        "vshrq_n_u64" => (1, 65, "shift amount out of range: expected 1..=64"),
        "vshrn_n_u64" => (1, 33, "shift amount out of range: expected 1..=32"),
        "vextq_u8" | "vgetq_lane_s8" | "vgetq_lane_u8" | "vsetq_lane_u8" => {
            (0, 16, "lane index out of range")
        }
        "vextq_u16" | "vgetq_lane_u16" => (0, 8, "lane index out of range"),
        "vextq_u32" => (0, 4, "lane index out of range"),
        name if module_name == "neon_memory" => {
            // The type suffix gives the lane width, and `q` indicates a
            // 128-bit vector. This covers all load/store lane specializations.
            let (operation, lane) = name.split_once("_lane_")?;
            let lane_width = lane.get(1..)?.parse::<u128>().ok()?;
            let width = if operation.ends_with('q') {
                128u128
            } else {
                64u128
            };
            (0, width.checked_div(lane_width)?, "lane index out of range")
        }
        _ => return None,
    };
    (!valid_immediate(0, lower, upper)).then_some(message)
}

fn neon_shift_bounds(name: &str) -> Option<(u128, u128)> {
    let (operation, lane) = name.split_once("_n_")?;
    let width = lane.get(1..)?.parse::<u128>().ok()?;
    let operation = operation
        .strip_suffix("_high")
        .unwrap_or(operation)
        .trim_end_matches(['q', 'b', 'h', 's', 'd']);
    Some(match operation {
        "vshl" | "vqshl" | "vqshlu" | "vsli" => (0, width),
        "vshll" => (0, width + 1),
        "vshrn" | "vrshrn" | "vqshrn" | "vqrshrn" | "vqshrun" | "vqrshrun" => (1, width / 2 + 1),
        "vshr" | "vrshr" | "vsri" | "vsra" | "vrsra" => (1, width + 1),
        _ => return None,
    })
}

fn neon_lane_transfer_bounds(name: &str) -> Option<(u128, Option<u128>)> {
    let (operation, suffix) = name.rsplit_once('_')?;
    let (first, second): (u128, Option<u128>) = match operation {
        "vget_lane" | "vset_lane" | "vext" | "vdup_lane" | "vdupq_lane" => (64, None),
        "vgetq_lane" | "vsetq_lane" | "vextq" | "vdup_laneq" | "vdupq_laneq" => (128, None),
        "vdupb_lane" | "vduph_lane" | "vdups_lane" | "vdupd_lane" => (64, None),
        "vdupb_laneq" | "vduph_laneq" | "vdups_laneq" | "vdupd_laneq" => (128, None),
        "vcopy_lane" => (64, Some(64)),
        "vcopy_laneq" => (64, Some(128)),
        "vcopyq_lane" => (128, Some(64)),
        "vcopyq_laneq" => (128, Some(128)),
        _ => return None,
    };
    let width = suffix.get(1..)?.parse::<u128>().ok()?;
    Some((first.checked_div(width)?, second.map(|bits| bits / width)))
}

/// Every instance of a function with a body that the program needs, in
/// the order they were found; or an error if a generic function needs
/// instances of itself without end. A call of a trait's method is of
/// the `impl` block's method for its types. As rustc does for a program,
/// they are found from `main`: other functions nothing calls are not
/// built, nor are the instances only they need.
pub fn collect(hir: &Hir, sigs: &Signatures, mir: &FileMir) -> Result<Vec<Instance>, Diagnostic> {
    collect_all(hir, sigs, mir, 1).map(|c| c.instances)
}

/// The instances a program needs, and those of them whose address it
/// takes ([`Constant::Fn`]), which must be callable through a pointer.
#[derive(Debug, Default)]
pub struct Collected {
    pub instances: Vec<Instance>,
    pub reified: FxHashSet<Instance>,
    /// Constants evaluated after their reachable caller supplies concrete arguments.
    /// The ones that only known instances use are missing.
    pub const_values: FxHashMap<flux_ty::ConstInstance, crate::eval::Value>,
    /// What the next build can take, if the collection had a [`Replay`].
    pub replayed: Option<Replayed>,
}

/// [`collect`] on `workers` threads, with the instances whose address is taken.
pub fn collect_all(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    workers: usize,
) -> Result<Collected, Diagnostic> {
    collect_program(hir, sigs, mir, workers, None)
}

/// [`collect_all`], which takes from `replay` what the last build of the
/// program found in the instances whose bodies are unchanged. The caller
/// has checked that the program's items and interfaces are the same.
pub fn collect_program(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    workers: usize,
    replay: Option<Replay<'_>>,
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        None,
        &[],
        StaticRoots::All,
        None,
        workers,
        replay,
    )
}

/// Collects executable roots and additional concrete instances in one traversal.
/// Main, runtime initialization, termination, stdout flush and static roots remain active.
pub fn collect_all_with_roots(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    additional_roots: &[Instance],
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        None,
        additional_roots,
        StaticRoots::All,
        None,
        1,
        None,
    )
}

/// Collects instances reachable from explicit roots, without an executable entry point.
pub fn collect_from_roots(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        Some(roots),
        &[],
        StaticRoots::All,
        None,
        1,
        None,
    )
}

/// Collects explicit roots and only the selected crates' static initializers.
/// Other crates' statics belong to their own separately compiled objects.
pub fn collect_from_roots_in_crates(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    static_crates: &[flux_hir::CrateId],
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        Some(roots),
        &[],
        StaticRoots::Crates(static_crates),
        None,
        1,
        None,
    )
}

/// Collects executable roots with an explicit set of retained static definitions.
pub fn collect_all_with_roots_and_statics(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    additional_roots: &[Instance],
    statics: &[flux_hir::ConstId],
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        None,
        additional_roots,
        StaticRoots::Items(statics),
        None,
        1,
        None,
    )
}

/// Collects library instances and only its retained static definitions.
pub fn collect_from_roots_and_statics(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    statics: &[flux_hir::ConstId],
) -> Result<Collected, Diagnostic> {
    collect_library(hir, sigs, mir, roots, statics, None, 1)
}

/// Collects a library's instances using the given worker budget. Another
/// object defines an instance for which `native_leaf` is true.
pub fn collect_library(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    statics: &[flux_hir::ConstId],
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        Some(roots),
        &[],
        StaticRoots::Items(statics),
        native_leaf,
        workers,
        None,
    )
}

/// Collects executable instances, treating dependency definitions supplied by
/// native objects as leaves. The roots must include those objects' requirements.
pub fn collect_linked_executable(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    additional_roots: &[Instance],
    statics: &[flux_hir::ConstId],
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
) -> Result<Collected, Diagnostic> {
    collect_linked_executable_with_workers(
        hir,
        sigs,
        mir,
        additional_roots,
        statics,
        native_leaf,
        1,
    )
}

/// Scans linked executable instances with a reserved worker budget.
/// `native_leaf` runs on the collector thread and may be queried ahead of scans.
pub fn collect_linked_executable_with_workers(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    additional_roots: &[Instance],
    statics: &[flux_hir::ConstId],
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        None,
        additional_roots,
        StaticRoots::Items(statics),
        native_leaf,
        workers,
        None,
    )
}

/// Collects an explicit dependency closure without adding executable roots.
/// The native objects supplying leaves must be supplied to the final link.
pub fn collect_linked_roots(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
) -> Result<Collected, Diagnostic> {
    collect_linked_roots_with_workers(hir, sigs, mir, roots, native_leaf, 1)
}

/// Collects explicit roots while scanning instances within the worker budget.
pub fn collect_linked_roots_with_workers(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
) -> Result<Collected, Diagnostic> {
    collect_roots(
        hir,
        sigs,
        mir,
        Some(roots),
        &[],
        StaticRoots::Items(&[]),
        native_leaf,
        workers,
        None,
    )
}

enum StaticRoots<'a> {
    All,
    Crates(&'a [flux_hir::CrateId]),
    Items(&'a [flux_hir::ConstId]),
}

fn too_big(ty: Ty, range: flux_syntax::TextRange, file: flux_hir::FileId) -> Diagnostic {
    Diagnostic {
        file,
        range,
        message: crate::layout::too_big(ty),
    }
}

/// Where `body` first stores a value in `local`.
fn local_range(body: &Body, local: crate::Local) -> Option<flux_syntax::TextRange> {
    body.blocks.values().find_map(|data| {
        let statement = data.statements.iter().find_map(|s| match &s.kind {
            StatementKind::Assign(dest, _) if dest.local == local => Some(s.range),
            _ => None,
        });
        statement.or(match &data.terminator.kind {
            TerminatorKind::Call { dest, .. } if dest.local == local => Some(data.terminator.range),
            _ => None,
        })
    })
}

/// What one instance uses, in order.
struct Uses {
    file: flux_hir::FileId,
    found: Vec<Use>,
    /// Why the search stopped early, after everything in `found`.
    error: Option<Diagnostic>,
}

enum Use {
    /// Its address is taken.
    Reified(Instance),
    /// It needs code, for the operation in the range.
    Reached(Instance, flux_syntax::TextRange),
}

impl Uses {
    fn reified(&mut self, instance: Instance) {
        self.found.push(Use::Reified(instance));
    }

    fn reach(&mut self, instance: Instance, range: flux_syntax::TextRange) {
        self.found.push(Use::Reached(instance, range));
    }
}

fn unsizing(block: &BasicBlockData) -> impl Iterator<Item = (&Operand, Ty)> {
    block.statements.iter().filter_map(|statement| {
        if let StatementKind::Assign(_, Rvalue::Unsize(operand, ty)) = &statement.kind {
            Some((operand, *ty))
        } else {
            None
        }
    })
}

fn address_constants(block: &BasicBlockData) -> impl Iterator<Item = &Constant> {
    block
        .statements
        .iter()
        .filter_map(|statement| match &statement.kind {
            StatementKind::Assign(_, rvalue) => Some(rvalue),
            _ => None,
        })
        .flat_map(Rvalue::operands)
        .chain(block.terminator.kind.operands())
        .filter_map(|operand| match operand {
            Operand::Const(
                constant @ (Constant::Fn { .. }
                | Constant::Static { .. }
                | Constant::Item { .. }
                | Constant::ItemRef { .. }
                | Constant::Inline { .. }
                | Constant::Promoted { .. }),
            ) => Some(constant),
            _ => None,
        })
}

/// Encodes the parts of an ordinary checked body read by instance collection.
/// The caller must separately bind declarations, layouts, constant evaluation
/// inputs, and the full bodies of closures used by generated coroutines.
pub fn encode_collection_inputs(
    body: &Body,
    sigs: &Signatures,
    e: &mut Encoder,
) -> Result<(), Error> {
    encode_reachability_local_types(body, e)?;
    body.inline_constants.encode(e)?;
    body.promoted.encode(e)?;
    body.blocks.len().encode(e)?;
    for block in body.blocks.values() {
        for (operand, ty) in unsizing(block) {
            true.encode(e)?;
            (body.operand_ty(operand, sigs), ty).encode(e)?;
        }
        false.encode(e)?;
        for value in address_constants(block) {
            true.encode(e)?;
            value.encode(e)?;
        }
        false.encode(e)?;
        match &block.terminator.kind {
            TerminatorKind::Call {
                func, generic_args, ..
            } => (1u8, func, generic_args).encode(e)?,
            TerminatorKind::Assert { msg, .. } => (2u8, msg.lang_fn()).encode(e)?,
            TerminatorKind::Drop { place, .. } => (3u8, body.place_ty(place, sigs)).encode(e)?,
            _ => 0u8.encode(e)?,
        }
    }
    Ok(())
}

/// Encodes local types for native reachability and instance collection.
/// Machine integers contain no function items or unsupported layouts. An
/// operation that can observe a local's type encodes that type separately.
pub fn encode_reachability_local_types(body: &Body, e: &mut Encoder) -> Result<(), Error> {
    for local in body
        .locals
        .values()
        .filter(|local| local.ty.as_int().is_none())
    {
        true.encode(e)?;
        local.ty.encode(e)?;
    }
    false.encode(e)
}

/// Finds what instances use. The answers depend only on the program; the
/// fields that change are caches.
struct Scan<'a> {
    hir: &'a Hir,
    sigs: &'a Signatures,
    mir: &'a FileMir,
    /// The functions in each static's value, including none.
    static_functions: FxHashMap<flux_hir::ConstId, Vec<Instance>>,
    object_layouts: crate::layout::Layouts<'a>,
    /// The types known not to be too big.
    measured: FxHashSet<Ty>,
    /// Types whose full child trees have valid trait object tails.
    checked_tails: FxHashSet<Ty>,
    evaluator: crate::eval::Evaluator<'a>,
    const_values: FxHashMap<flux_ty::ConstInstance, crate::eval::Value>,
    drop_calls: Option<DropCalls>,
}

impl<'a> Scan<'a> {
    fn new(
        hir: &'a Hir,
        sigs: &'a Signatures,
        mir: &'a FileMir,
        names: &'a dyn Fn(flux_hir::ConstId) -> String,
    ) -> Self {
        Scan {
            hir,
            sigs,
            mir,
            static_functions: FxHashMap::default(),
            object_layouts: crate::layout::Layouts::new(&hir.items, sigs, &mir.discriminants),
            measured: FxHashSet::default(),
            checked_tails: FxHashSet::default(),
            evaluator: crate::eval::Evaluator::new(
                &hir.items,
                sigs,
                &mir.bodies,
                &mir.consts,
                names,
            )
            .with_file_mir(mir),
            const_values: FxHashMap::default(),
            drop_calls: std::env::var_os("FLUX_EXPERIMENT_MONO_DROP_CACHE")
                .is_some()
                .then(DropCalls::new),
        }
    }

    fn uses(&mut self, caller: Instance) -> Uses {
        let mut uses = Uses {
            file: self.hir.items.functions[caller.function].loc.file,
            found: Vec::new(),
            error: None,
        };
        uses.error = self.find(caller, &mut uses).err();
        uses
    }

    fn find(&mut self, caller: Instance, uses: &mut Uses) -> Result<(), Diagnostic> {
        let (hir, sigs, mir) = (self.hir, self.sigs, self.mir);
        let items = &hir.items;
        let Scan {
            static_functions,
            object_layouts,
            measured,
            checked_tails,
            evaluator,
            const_values,
            drop_calls,
            ..
        } = self;
        if let Some(message) = neon_immediate_error(items, caller) {
            let function = &items.functions[caller.function];
            let mut error = Diagnostic::new(function.def_range, message);
            error.file = function.loc.file;
            return Err(error);
        }
        let shim;
        let (body, caller_args) =
            if let Some(generated) = crate::coroutine::body_of(hir, sigs, mir, caller) {
                shim = generated;
                (&shim, &[][..])
            } else {
                mir.function_body(items, sigs, caller.function)
                    .map_err(|error| {
                        let data = &items.functions[caller.function];
                        let mut diagnostic = Diagnostic::new(data.def_range, error.to_string());
                        diagnostic.file = data.loc.file;
                        diagnostic
                    })?;
                match mir.instance_body(items, sigs, caller) {
                    Some(found) => found,
                    None => {
                        shim = builtin_shim(&hir.items, sigs, caller, mir.panic_strategy)
                            .expect("instances have bodies");
                        (&shim, caller.args)
                    }
                }
            };
        // A closure's body is in the file that defines the closure, not in
        // that of the `Fn` method `caller` names.
        let closure = caller.args.first().and_then(|ty| match ty.kind() {
            TyKind::Closure(id, _) => Some(id.owner),
            _ => None,
        });
        let file = match (body.owner, closure) {
            (Some(owner), _) => items.functions[owner].loc.file,
            (None, Some(flux_ty::ClosureOwner::Const(konst))) => items.consts[konst].loc.file,
            (None, _) => items.functions[caller.function].loc.file,
        };
        uses.file = file;
        // A generic wrapper can acquire a vtable tail only at this instance.
        // Validate its represented prefix chain before intrinsic expansion.
        let mut types: Vec<_> = body
            .locals
            .values()
            .map(|local| flux_solve::traits::instance_ty(items, sigs, local.ty, caller_args))
            .collect();
        for (local, &ty) in types.iter().enumerate() {
            if measured.insert(ty) && object_layouts.of(ty).size >= crate::layout::TOO_BIG {
                // A worker may scan a later use before an earlier one.
                measured.remove(&ty);
                let range = local_range(body, crate::Local::from_raw(local as u32))
                    .unwrap_or(items.functions[caller.function].def_range);
                return Err(too_big(ty, range, file));
            }
        }
        while let Some(ty) = types.pop() {
            if !checked_tails.insert(ty) {
                continue;
            }
            if matches!(ty.kind(), TyKind::Adt(..))
                && sigs.metadata(ty) == flux_ty::Metadata::VTable
                && object_layouts.vtable_layout(ty).is_none()
            {
                // This worker can scan a later use first. Forget the partial
                // traversal so an earlier use still reports its own error.
                checked_tails.clear();
                let owner = &items.functions[body.owner.unwrap_or(caller.function)];
                let mut error = Diagnostic::new(
                    owner.def_range,
                    "this trait object tail layout is not supported yet",
                );
                error.file = owner.loc.file;
                return Err(error);
            }
            types.extend(ty.children());
        }
        for data in body.blocks.values() {
            // Functions whose address is taken.
            // A vtable's methods, for a value made a trait object.
            for (op, to) in unsizing(data) {
                let from = flux_solve::traits::instance_ty(
                    &hir.items,
                    sigs,
                    body.operand_ty(op, sigs),
                    caller_args,
                );
                let to = flux_solve::traits::instance_ty(&hir.items, sigs, to, caller_args);
                let mut vtables = Vec::new();
                if let (Some(concrete), Some(object)) =
                    (pointee(items, sigs, from), pointee(items, sigs, to))
                    && let Some((concrete, object)) =
                        flux_solve::object_unsize(sigs, concrete, object)
                    && object.is_dyn()
                    && !concrete.is_dyn()
                {
                    vtables.push((object, concrete));
                }
                while let Some((object, concrete)) = vtables.pop() {
                    let drop = crate::vtable::drop_entry(&hir.items, sigs, concrete)
                        .map(crate::vtable::Entry::Method);
                    let entries = crate::vtable::entries(&hir.items, sigs, object, concrete);
                    for entry in drop.into_iter().chain(entries) {
                        match entry {
                            crate::vtable::Entry::Method(instance) => {
                                uses.reified(instance);
                                let has_body = mir.has_instance_body(items, instance)
                                    || is_builtin_shim(&hir.items, instance);
                                if has_body {
                                    uses.reach(instance, data.terminator.range);
                                }
                            }
                            crate::vtable::Entry::Super(sup) => {
                                vtables.push((sup, concrete));
                            }
                            crate::vtable::Entry::Null => {}
                        }
                    }
                }
            }
            for constant in address_constants(data) {
                let mut found = Vec::new();
                match constant {
                    Constant::Fn { function, args, .. } => {
                        let instance = Instance {
                            function: *function,
                            args: instance_args(items, sigs, args, caller_args),
                        };
                        found.push(flux_solve::traits::resolve_instance(items, sigs, instance));
                    }
                    Constant::Static { id, .. } => {
                        if let Some(known) = static_functions.get(id) {
                            found.extend_from_slice(known);
                        } else if mir.const_values.deferred.contains(*id) {
                            // Deferred data holds no function or vtable.
                        } else if let Some(value) = mir
                            .const_values
                            .get_checked(*id, &[], items, sigs)
                            .map_err(|error| {
                                let def = &items.consts[*id];
                                let mut diagnostic =
                                    Diagnostic::new(def.def_range, error.to_string());
                                diagnostic.file = def.loc.file;
                                diagnostic
                            })?
                        {
                            value_functions(value, &mir.const_values, items, sigs, &mut found);
                            static_functions.insert(*id, found.clone());
                        }
                    }
                    Constant::Item { id, args, ty } | Constant::ItemRef { id, args, ty } => {
                        let ty = flux_solve::traits::instance_ty(items, sigs, *ty, caller_args);
                        if !may_contain_function_address(items, sigs, ty) {
                            continue;
                        }
                        let c = flux_ty::ConstInstance {
                            konst: *id,
                            args: instance_args(items, sigs, args, caller_args),
                        };
                        let c = flux_solve::traits::resolve_const(items, sigs, c);
                        // Deferred data holds no function or vtable.
                        if c.args.is_empty() && mir.const_values.deferred.contains(c.konst) {
                            continue;
                        }
                        let checked = mir
                            .const_values
                            .get_checked(c.konst, c.args, items, sigs)
                            .map_err(|error| {
                                let def = &items.consts[c.konst];
                                let mut diagnostic =
                                    Diagnostic::new(def.def_range, error.to_string());
                                diagnostic.file = def.loc.file;
                                diagnostic
                            })?;
                        let value = if let Some(value) = checked {
                            value
                        } else {
                            if let std::collections::hash_map::Entry::Vacant(entry) =
                                const_values.entry(c)
                            {
                                let value = evaluator.eval_instance(c).map_err(|error| {
                                    let mut d = Diagnostic::new(error.range, error.message);
                                    d.file = items.consts[c.konst].loc.file;
                                    d
                                })?;
                                entry.insert(value);
                            }
                            &const_values[&c]
                        };
                        value_functions(value, &mir.const_values, items, sigs, &mut found);
                    }
                    Constant::Inline { index, .. } => {
                        let value = evaluator
                            .eval_inline_constant_reused(
                                &body.inline_constants[*index as usize],
                                caller_args,
                                data.terminator.range,
                            )
                            .map_err(|error| Diagnostic {
                                file,
                                range: error.range,
                                message: error.message,
                            })?;
                        value_functions(&value, &mir.const_values, items, sigs, &mut found);
                    }
                    Constant::Promoted { index, .. } => {
                        let original = &body.promoted[*index as usize];
                        let value = if caller_args.is_empty() && !value_mentions_opaques(original) {
                            Cow::Borrowed(original)
                        } else {
                            Cow::Owned(original.map_types_and_functions(
                                &|ty| flux_solve::traits::instance_ty(items, sigs, ty, caller_args),
                                &|instance| {
                                    flux_solve::traits::resolve_instance(
                                        items,
                                        sigs,
                                        Instance {
                                            function: instance.function,
                                            args: instance_args(
                                                items,
                                                sigs,
                                                instance.args,
                                                caller_args,
                                            ),
                                        },
                                    )
                                },
                            ))
                        };
                        value_functions(&value, &mir.const_values, items, sigs, &mut found);
                    }
                    _ => {}
                }
                for instance in found {
                    uses.reified(instance);
                    let has_body =
                        mir.has_instance_body(items, instance) || is_builtin_shim(items, instance);
                    if has_body {
                        uses.reach(instance, data.terminator.range);
                    }
                }
            }
            if let TerminatorKind::Call {
                func, generic_args, ..
            } = &data.terminator.kind
                && items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::SizeOf)
                && let [ty] = instance_args(items, sigs, generic_args, caller_args)
                && measured.insert(*ty)
                && object_layouts.of(*ty).size >= crate::layout::TOO_BIG
            {
                measured.remove(ty);
                return Err(too_big(*ty, data.terminator.range, file));
            }
            let single;
            let callees: Cow<'_, [Instance]> = match &data.terminator.kind {
                TerminatorKind::Call {
                    func, generic_args, ..
                } if items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::BoxCallOnce) => {
                    single =
                        box_call_once(items, instance_args(items, sigs, generic_args, caller_args));
                    Cow::Borrowed(std::slice::from_ref(&single))
                }
                TerminatorKind::Call {
                    func, generic_args, ..
                } if items.functions[*func].intrinsic
                    == Some(flux_hir::Intrinsic::SizedDispatch) =>
                {
                    let args = instance_args(items, sigs, generic_args, caller_args);
                    let function =
                        flux_ty::sized_dispatch::select(sigs, *func, args).map_err(|message| {
                            let mut error = Diagnostic::new(data.terminator.range, message);
                            error.file = file;
                            error
                        })?;
                    single = Instance { function, args };
                    Cow::Borrowed(std::slice::from_ref(&single))
                }
                // What dropping in place drops.
                TerminatorKind::Call {
                    func, generic_args, ..
                } if hir.items.functions[*func].intrinsic.is_some()
                    && hir.items.functions[*func].name.as_str() == "drop_in_place" =>
                {
                    let ty = instance_args(&hir.items, sigs, generic_args, caller_args)
                        .first()
                        .copied()
                        .unwrap_or(Ty::ERROR);
                    Cow::Owned(drop_in_place_instances(items, sigs, ty))
                }
                TerminatorKind::Call {
                    func, generic_args, ..
                } => {
                    single = Instance {
                        function: *func,
                        args: instance_args(&hir.items, sigs, generic_args, caller_args),
                    };
                    Cow::Borrowed(std::slice::from_ref(&single))
                }
                // What a failed check calls.
                TerminatorKind::Assert { msg, .. } => {
                    if let Some(&function) = items.lang_fns.get(&Symbol::intern(msg.lang_fn())) {
                        single = Instance {
                            function,
                            args: &[],
                        };
                        Cow::Borrowed(std::slice::from_ref(&single))
                    } else {
                        Cow::Borrowed(&[])
                    }
                }
                TerminatorKind::Drop { place, .. } => {
                    let ty = body.place_ty(place, sigs);
                    let ty = flux_solve::traits::instance_ty(&hir.items, sigs, ty, caller_args);
                    drop_calls_for(drop_calls, items, sigs, ty)
                }
                _ => continue,
            };
            for &callee in callees.iter() {
                let callee = flux_solve::traits::resolve_instance(&hir.items, sigs, callee);
                // Through a vtable, whose methods are collected where
                // values become trait objects.
                if crate::vtable::virtual_call(&hir.items, callee).is_some() {
                    continue;
                }
                let callee_data = &hir.items.functions[callee.function];
                let name = callee_data.name;
                if hir.items.is_core(callee_data.loc.module)
                    && (name.as_str().starts_with("_mm") || name.as_str().starts_with("__x86_mm"))
                    // The unmasked 512-bit byte align accepts any i32 in rustc.
                    && name.as_str() != "_mm512_alignr_epi8"
                    && !callee.args.is_empty()
                {
                    let limit = if matches!(name.as_str(), "_mm_prefetch" | "__x86_mm_prefetch") {
                        8
                    } else if matches!(
                        name.as_str(),
                        "_mm256_extracti128_si256" | "_mm256_insertf128_si256"
                    ) {
                        2
                    } else if matches!(
                        name.as_str(),
                        "_mm_extract_epi32"
                            | "__x86_mm_extract_epi32"
                            | "_mm512_extracti32x4_epi32"
                    ) {
                        4
                    } else {
                        256
                    };
                    if !matches!(callee.args.first().map(|ty| ty.kind()), Some(TyKind::Value(v)) if v.bits() < limit)
                    {
                        let mut d =
                            Diagnostic::new(data.terminator.range, "immediate out of range");
                        d.file = file;
                        return Err(d);
                    }
                }

                if hir.items.is_core(callee_data.loc.module)
                    && matches!(
                        name.as_str(),
                        "vgetq_lane_u64"
                            | "vget_lane_u64"
                            | "__neon_vgetq_lane_u64"
                            | "__neon_vget_lane_u64"
                    )
                {
                    let limit =
                        if matches!(name.as_str(), "vgetq_lane_u64" | "__neon_vgetq_lane_u64") {
                            2
                        } else {
                            1
                        };
                    if !matches!(callee.args.first().map(|ty| ty.kind()), Some(TyKind::Value(v)) if v.bits() < limit)
                    {
                        let mut d =
                            Diagnostic::new(data.terminator.range, "lane index out of range");
                        d.file = file;
                        return Err(d);
                    }
                }

                if hir.items.functions[callee.function]
                    .intrinsic
                    .is_some_and(|intrinsic| !intrinsic.is_coroutine())
                {
                    if let Some((op, _, word)) =
                        atomic_intrinsic(hir.items.functions[callee.function].name.as_str())
                    {
                        let sig = flux_solve::traits::instance_sig(
                            &hir.items,
                            sigs,
                            callee.function,
                            callee.args,
                        );
                        if !valid_atomic_signature(op, word, callee.args, &sig) {
                            let mut d = Diagnostic::new(
                                data.terminator.range,
                                if word == AtomicWord::Ptr {
                                    "atomic intrinsic requires naturally aligned thin pointer storage and an exact pointer signature"
                                } else if word == AtomicWord::U8 {
                                    "atomic intrinsic requires u8 storage and an exact scalar signature"
                                } else if word == AtomicWord::U16 {
                                    "atomic intrinsic requires u16 storage and an exact scalar signature"
                                } else if word == AtomicWord::U32 {
                                    "atomic intrinsic requires naturally aligned u32 storage and an exact scalar signature"
                                } else {
                                    "atomic intrinsic requires naturally aligned usize storage and an exact scalar signature"
                                },
                            );
                            d.file = file;
                            return Err(d);
                        }
                    }
                    if hir.items.functions[callee.function].intrinsic
                        == Some(flux_hir::Intrinsic::ReadUnaligned)
                    {
                        let ty = callee.args.first().copied().unwrap_or(Ty::ERROR);
                        if !object_layouts.of(ty).exact || sigs.is_unsized(ty) {
                            let mut d = Diagnostic::new(
                                data.terminator.range,
                                "read_unaligned requires an exact sized layout",
                            );
                            d.file = file;
                            return Err(d);
                        }
                    }
                    if matches!(
                        hir.items.functions[callee.function].intrinsic,
                        Some(
                            flux_hir::Intrinsic::ReadVolatile | flux_hir::Intrinsic::WriteVolatile
                        )
                    ) {
                        let ty = callee.args.first().copied().unwrap_or(Ty::ERROR);
                        // Each eight bytes expands to one volatile access. Keep
                        // code size bounded while covering ordinary aggregates.
                        let supported = (object_layouts.of(ty).exact
                            && object_layouts.of(ty).size <= 4096)
                            || volatile_scalar(sigs, ty).is_some_and(|scalar| {
                                let layout = object_layouts.of(ty);
                                let scalar_layout = object_layouts.of(scalar);
                                layout.size == scalar_layout.size
                                    && layout.align == scalar_layout.align
                            });
                        if !supported {
                            let mut d = Diagnostic::new(
                                data.terminator.range,
                                "volatile operations support only scalars or aggregates up to 4096 bytes yet",
                            );
                            d.file = file;
                            return Err(d);
                        }
                    }
                    // A size that would not be rustc's.
                    let name = hir.items.functions[callee.function].name;
                    if matches!(name.as_str(), "size_of" | "align_of")
                        && let Some(&ty) = callee.args.first()
                        && !object_layouts.of(ty).exact
                    {
                        let mut d = Diagnostic::new(
                            data.terminator.range,
                            format!("`{name}` of `{ty}` is not supported yet"),
                        );
                        d.file = file;
                        return Err(d);
                    }
                    if name.as_str() == "__neon_vshrn_n_u16"
                        && !matches!(callee.args.first().map(|ty| ty.kind()), Some(TyKind::Value(v)) if (1..=8).contains(&v.bits()))
                    {
                        let mut d = Diagnostic::new(
                            data.terminator.range,
                            "shift amount out of range: expected 1..=8",
                        );
                        d.file = file;
                        return Err(d);
                    }
                    continue;
                }
                if !mir.has_instance_body(items, callee) && !is_builtin_shim(&hir.items, callee) {
                    continue;
                }
                uses.reach(callee, data.terminator.range);
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_roots(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: Option<&[Instance]>,
    additional_roots: &[Instance],
    statics: StaticRoots<'_>,
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
    replay: Option<Replay<'_>>,
) -> Result<Collected, Diagnostic> {
    let mut found = Found::new(hir, replay);
    let items = &hir.items;
    let root = items.module_of(items.main_crate());
    let main = mir.bodies.iter().map(|(id, _)| id).find(|&id| {
        let f = &items.functions[id];
        !items.uses_native_entry(items.main_crate())
            && f.name.as_str() == items.entry_function_name(items.main_crate())
            && f.loc.module == root
            && f.owner.is_none()
    });
    if let Some(roots) = roots {
        for &instance in roots {
            found.root(instance);
        }
    } else if let Some(function) = main {
        let instance = Instance {
            function,
            args: &[],
        };
        found.root(instance);
        let ret = flux_solve::traits::reveal(sigs, sigs[function].ret);
        if ret != Ty::UNIT
            && ret != Ty::NEVER
            && let Some(runner) = flux_ty::entry::main_runner(items, sigs)
        {
            found.reify(instance);
            found.root(Instance {
                function: runner,
                args: Ty::list(&[ret]),
            });
        }
        // Runtime hooks invoked around the user main function.
        for hook in ["args_init", "flush_stdout"] {
            if let Some(&function) = items.lang_fns.get(&Symbol::intern(hook))
                && mir.has_function_body(function)
            {
                found.root(Instance {
                    function,
                    args: &[],
                });
            }
        }
    }
    if roots.is_none() {
        for (function, data) in items.functions.iter() {
            if !data.is_extern && data.link_name.is_some() && mir.has_function_body(function) {
                found.root(Instance {
                    function,
                    args: &[],
                });
            }
        }
    }
    for &instance in additional_roots {
        found.root(instance);
    }
    let names = |id| items.const_name(id);
    let mut scan = Scan::new(hir, sigs, mir, &names);
    // All statics are emitted, but an ordinary constant becomes a root only
    // when reachable code uses it. Otherwise an unused pointer could trigger
    // unbounded monomorphization of a function that is never called.
    for (id, item) in items.consts.iter() {
        let selected = match statics {
            StaticRoots::All => true,
            StaticRoots::Crates(crates) => crates.contains(&items.modules[item.loc.module].krate),
            StaticRoots::Items(statics) => statics.contains(&id),
        };
        if item.is_static.is_none() || !selected || !mir.const_values.contains_item(id) {
            continue;
        }
        // Deferred data holds no function or vtable, so it stays unread.
        if mir.const_values.deferred.contains(id) {
            continue;
        }
        let Some(value) = mir
            .const_values
            .get_checked(id, &[], items, sigs)
            .map_err(|error| {
                let mut diagnostic = Diagnostic::new(item.def_range, error.to_string());
                diagnostic.file = item.loc.file;
                diagnostic
            })?
        else {
            continue;
        };
        let mut functions = Vec::new();
        value_functions(value, &mir.const_values, items, sigs, &mut functions);
        scan.static_functions.insert(id, functions.clone());
        for instance in functions {
            found.reify(instance);
            if mir.has_instance_body(items, instance) || is_builtin_shim(items, instance) {
                found.root(instance);
            }
        }
    }
    // Rustc evaluates inline constants in all monomorphic functions during
    // code generation, including unused ones. Generic function bodies defer
    // their expressions until an instance is requested.
    for (function, body) in mir
        .bodies
        .iter()
        .filter(|(_, body)| !body.inline_constants.is_empty())
    {
        let data = &items.functions[function];
        if !flux_ty::generic_names(items, data.owner, &data.generics).is_empty() {
            continue;
        }
        for constant in &body.inline_constants {
            scan.evaluator
                .eval_inline_constant_reused(constant, &[], data.def_range)
                .map_err(|error| Diagnostic {
                    file: data.loc.file,
                    range: error.range,
                    message: error.message,
                })?;
        }
    }
    let const_values = ahead::scan_in_order(&mut scan, &mut found, native_leaf, workers)?;
    // Code generation needs concrete types: a type that is an error or
    // a parameter here is a bug in flux, which must not reach it.
    let abstract_ty = |a: &Ty| a.has_error() || a.has_params() || a.has_infer();
    if let Some(bad) = found
        .instances
        .iter()
        .find(|i| i.args.iter().any(abstract_ty))
    {
        let f = &hir.items.functions[bad.function];
        let message = format!(
            "internal compiler error: an instance of `{}` with generic arguments that are not concrete types",
            items.function_path(f)
        );
        if cfg!(debug_assertions) {
            panic!("{message}");
        }
        let mut d = Diagnostic::new(f.def_range, message);
        d.file = f.loc.file;
        return Err(d);
    }
    Ok(found.finish(const_values))
}

/// Whether evaluating this stored type can reveal a function address. Scalar
/// constants stay in codegen's evaluator, outside the collector's large frame.
fn may_contain_function_address(items: &ItemTree, sigs: &Signatures, ty: Ty) -> bool {
    let mut pending = vec![(ty, Vec::new())];
    while let Some((ty, mut active)) = pending.pop() {
        let ty = flux_solve::traits::normalize(items, sigs, &[], ty);
        match ty.kind() {
            TyKind::FnPtr(_) | TyKind::Dynamic(_) | TyKind::RawPtr(..) => return true,
            TyKind::Opaque(_) => {
                let revealed = flux_solve::traits::reveal(sigs, ty);
                if revealed == ty {
                    return true;
                }
                pending.push((revealed, active));
            }
            TyKind::Ref(_, inner) => pending.push((inner, active)),
            TyKind::Array(inner, len) => {
                if matches!(inner.kind(), TyKind::Int(flux_ty::IntTy::U8))
                    && len.as_usize().is_none_or(|n| n >= 8)
                {
                    return true;
                }
                pending.push((inner, active));
            }
            TyKind::Slice(inner) => {
                if matches!(inner.kind(), TyKind::Int(flux_ty::IntTy::U8)) {
                    return true;
                }
                pending.push((inner, active));
            }
            TyKind::Adt(adt, args) => {
                // Unions, `MaybeUninit`, and recursive ADTs can store reinterpreted
                // pointer/function bytes or introduce function pointers via projection.
                if sigs.unions.contains(&adt.strukt)
                    || flux_solve::is_lang_struct(items, adt.strukt, "maybe_uninit")
                    || active.contains(&adt.strukt)
                {
                    return true;
                }
                active.push(adt.strukt);
                let children = flux_solve::contents(sigs, ty).unwrap_or(args);
                pending.extend(children.iter().map(|&child| (child, active.clone())));
            }
            TyKind::Tuple(fields) => {
                pending.extend(fields.iter().map(|&child| (child, active.clone())));
            }
            TyKind::Closure(_, _) => {
                pending.extend(
                    flux_solve::contents(sigs, ty)
                        .unwrap_or_default()
                        .iter()
                        .map(|&child| (child, active.clone())),
                );
            }
            _ => {}
        }
    }
    false
}

/// Function addresses nested in a constant's stored value.
pub(crate) fn value_functions<'a>(
    value: &'a crate::eval::Value,
    constants: &'a crate::eval::ConstValues,
    items: &ItemTree,
    sigs: &Signatures,
    out: &mut Vec<Instance>,
) {
    visit_value_references(
        [value],
        Some((constants, items, sigs)),
        |reference| match reference {
            ValueReference::Function(instance) => out.push(instance),
            ValueReference::Vtable(concrete, object) => {
                vtable_functions(items, sigs, concrete, object, out)
            }
        },
    );
}

pub(crate) enum ValueReference {
    Function(Instance),
    Vtable(Ty, Ty),
}

/// Visits references in already evaluated values. Without a constant table,
/// static references are left for the consumer to examine.
pub(crate) fn visit_value_references<'a>(
    roots: impl IntoIterator<Item = &'a crate::eval::Value>,
    constants: Option<(&'a crate::eval::ConstValues, &ItemTree, &Signatures)>,
    mut visit: impl FnMut(ValueReference),
) {
    use crate::eval::Value;
    let mut values: Vec<_> = roots.into_iter().collect();
    let mut globals = FxHashSet::default();
    let mut allocations = FxHashSet::default();
    while let Some(value) = values.pop() {
        match value {
            Value::Function(instance) => visit(ValueReference::Function(*instance)),
            Value::DynPointer {
                pointer,
                concrete,
                object,
                ..
            } => {
                visit(ValueReference::Vtable(*concrete, *object));
                if allocations.insert((0, std::sync::Arc::as_ptr(pointer) as usize)) {
                    values.push(pointer);
                }
            }
            Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                if allocations.insert((1, std::sync::Arc::as_ptr(fields) as *const Value as usize))
                {
                    values.extend(fields.iter());
                }
            }
            Value::Ref(value) | Value::Union { value, .. } | Value::InteriorRef(value)
                if allocations.insert((0, std::sync::Arc::as_ptr(value) as usize)) =>
            {
                values.push(value);
            }
            Value::PointerView { pointer, .. } | Value::PointerOffset { pointer, .. }
                if allocations.insert((0, std::sync::Arc::as_ptr(pointer) as usize)) =>
            {
                values.push(pointer);
            }
            Value::Memory { bytes, .. } => {
                if allocations.insert((2, std::sync::Arc::as_ptr(bytes) as usize)) {
                    values.extend(bytes.pointers().map(|(_, _, value)| value));
                }
            }
            Value::Static(id) | Value::StaticPart { id, .. } if globals.insert(*id) => {
                // Deferred data holds no reference, so it stays unread.
                if let Some(value) = constants.and_then(|(constants, items, sigs)| {
                    if constants.deferred.contains(*id) {
                        return None;
                    }
                    constants.get_checked(*id, &[], items, sigs).ok().flatten()
                }) {
                    values.push(value);
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn vtable_functions(
    items: &ItemTree,
    sigs: &Signatures,
    concrete: Ty,
    object: Ty,
    out: &mut Vec<Instance>,
) {
    let (concrete, object) =
        flux_solve::object_unsize(sigs, concrete, object).unwrap_or((concrete, object));
    let mut pending = vec![object];
    let mut seen = FxHashSet::default();
    while let Some(object) = pending.pop() {
        if !seen.insert(object) {
            continue;
        }
        if let Some(drop) = crate::vtable::drop_entry(items, sigs, concrete) {
            out.push(drop);
        }
        for entry in crate::vtable::entries(items, sigs, object, concrete) {
            match entry {
                crate::vtable::Entry::Method(instance) => out.push(instance),
                crate::vtable::Entry::Super(object) => pending.push(object),
                crate::vtable::Entry::Null => {}
            }
        }
    }
}

/// What a pointer type (or single-pointer `CoerceUnsized` wrapper ADT such as `Pin<Box<T>>`) points to.
fn pointee(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Option<Ty> {
    fn inner(items: &ItemTree, sigs: &Signatures, ty: Ty, depth: u32) -> Option<Ty> {
        if depth > 32 {
            return None;
        }
        match ty.kind() {
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => Some(t),
            _ => flux_solve::box_pointee(ty)
                .or_else(|| flux_ty::shared_pointee(items, ty))
                .or_else(|| flux_ty::nonnull_pointee(items, ty))
                .or_else(|| {
                    let TyKind::Adt(adt, _) = ty.kind() else {
                        return None;
                    };
                    if sigs.unions.contains(&adt.strukt)
                        || items.structs[adt.strukt].variants.is_some()
                    {
                        return None;
                    }
                    let fields = flux_solve::fields(sigs, ty)?;
                    let mut found = None;
                    for &field in fields {
                        if let Some(p) = inner(items, sigs, field, depth + 1) {
                            if found.is_some() {
                                return None;
                            }
                            found = Some(p);
                        }
                    }
                    found
                }),
        }
    }
    inner(items, sigs, ty, 0)
}

struct DropCalls {
    instances: FxHashMap<Ty, Vec<Instance>>,
    remaining: usize,
}

impl DropCalls {
    fn new() -> Self {
        Self {
            instances: FxHashMap::default(),
            remaining: 32 * 1024,
        }
    }
}

fn drop_calls_for<'a>(
    cache: &'a mut Option<DropCalls>,
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
) -> Cow<'a, [Instance]> {
    use std::collections::hash_map::Entry;

    let Some(cache) = cache else {
        return Cow::Owned(drop_instances(items, sigs, ty));
    };
    // The collector only needs the called instances. The destination place
    // affects the generated glue, but not which destructors it invokes.
    let can_retain = cache.instances.len() < 4096;
    match cache.instances.entry(ty) {
        Entry::Occupied(entry) => Cow::Borrowed(entry.into_mut()),
        Entry::Vacant(entry) => {
            let instances = drop_instances(items, sigs, ty);
            if can_retain && let Some(remaining) = cache.remaining.checked_sub(instances.capacity())
            {
                cache.remaining = remaining;
                Cow::Borrowed(entry.insert(instances))
            } else {
                Cow::Owned(instances)
            }
        }
    }
}

/// The instances a drop of a `ty` calls where it stands.
fn drop_instances(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Vec<Instance> {
    let calls = DropFunctions::new(items, sigs);
    let mut found = Vec::new();
    calls.value(ty, &mut found);
    found
}

/// The instances the glue of a `ty` calls where `drop_in_place` expands
/// to it.
fn drop_in_place_instances(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Vec<Instance> {
    let calls = DropFunctions::new(items, sigs);
    let mut found = Vec::new();
    match ty.kind() {
        // Its elements, in a loop.
        TyKind::Slice(elem) => calls.value(elem, &mut found),
        _ => calls.parts(ty, &mut found),
    }
    found
}

struct DropFunctions<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    drop: Option<FunctionId>,
}

impl<'a> DropFunctions<'a> {
    fn new(items: &'a ItemTree, sigs: &'a Signatures) -> Self {
        DropFunctions {
            items,
            sigs,
            drop: drop_fn(items),
        }
    }

    fn value(&self, ty: Ty, found: &mut Vec<Instance>) {
        match shared_glue(self.items, self.sigs, ty) {
            Some(function) => found.push(Instance {
                function,
                args: Ty::list(&[ty]),
            }),
            None => self.parts(ty, found),
        }
    }

    fn parts(&self, ty: Ty, found: &mut Vec<Instance>) {
        let Some(function) = self.drop else {
            return;
        };
        let (has_drop, contents) = drop_contents(self.items, self.sigs, ty);
        if has_drop {
            found.push(Instance {
                function,
                args: Ty::list(&[ty]),
            });
        }
        match contents {
            DropContents::Fields { types, .. } => {
                for &field in types {
                    self.value(field, found);
                }
            }
            DropContents::Variants(_, variants) => {
                for &field in variants.into_iter().flatten() {
                    self.value(field, found);
                }
            }
            DropContents::Array(elem, len) if len > 0 => self.value(elem, found),
            DropContents::Slice(elem) => self.value(elem, found),
            DropContents::Array(..) | DropContents::None | DropContents::Dynamic => {}
        }
    }
}

/// `args`, in terms of a caller's parameters, for its instance with
/// `caller_args`: substituted, with opaque types revealed and associated
/// types normalized, as [`subst_body`] makes them.
fn instance_args(
    items: &ItemTree,
    sigs: &Signatures,
    args: &[Ty],
    caller_args: &[Ty],
) -> GenericArgs {
    if caller_args.is_empty() && !args.iter().any(|a| a.has_opaques()) {
        return Ty::list(args);
    }
    let list: Vec<Ty> = args
        .iter()
        .map(|&a| flux_solve::traits::instance_ty(items, sigs, a, caller_args))
        .collect();
    Ty::list(&list)
}

fn operand_mentions_opaques(op: &Operand) -> bool {
    match op {
        Operand::Const(
            Constant::Fn { args, ty, .. }
            | Constant::Item { args, ty, .. }
            | Constant::ItemRef { args, ty, .. },
        ) => ty.has_opaques() || args.iter().any(|a| a.has_opaques()),
        Operand::Const(
            Constant::FnItem(ty)
            | Constant::Static { ty, .. }
            | Constant::Promoted { ty, .. }
            | Constant::Inline { ty, .. },
        ) => ty.has_opaques(),
        Operand::Const(Constant::TyConst { value, ty }) => value.has_opaques() || ty.has_opaques(),
        _ => false,
    }
}

fn value_mentions_opaques(value: &crate::eval::Value) -> bool {
    use crate::eval::Value;
    match value {
        Value::Function(instance) => instance.args.iter().any(|a| a.has_opaques()),
        Value::Aggregate(fields) | Value::Variant { fields, .. } => {
            fields.iter().any(value_mentions_opaques)
        }
        Value::Ref(inner) | Value::InteriorRef(inner) | Value::Union { value: inner, .. } => {
            value_mentions_opaques(inner)
        }
        Value::PointerView {
            pointer,
            source,
            target,
        }
        | Value::PointerOffset {
            pointer,
            source,
            target,
            ..
        } => source.has_opaques() || target.has_opaques() || value_mentions_opaques(pointer),
        Value::DynPointer {
            pointer,
            concrete,
            object,
            ..
        } => concrete.has_opaques() || object.has_opaques() || value_mentions_opaques(pointer),
        Value::Uninit(ty) | Value::ByteFill { ty, .. } => ty.has_opaques(),
        Value::Memory { ty, bytes } => {
            ty.has_opaques()
                || bytes
                    .pointers()
                    .any(|(_, reloc_ty, val)| reloc_ty.has_opaques() || value_mentions_opaques(val))
        }
        _ => false,
    }
}

/// Whether `body` mentions opaque types, which its instances reveal.
fn mentions_opaques(body: &Body) -> bool {
    body.locals.values().any(|l| l.ty.has_opaques())
        || body.inline_constants.iter().any(mentions_opaques)
        || body.promoted.iter().any(value_mentions_opaques)
        || body.blocks.values().any(|data| {
            let stmt_opaque = data.statements.iter().any(|statement| {
                let StatementKind::Assign(_, rvalue) = &statement.kind else {
                    return false;
                };
                match rvalue {
                    Rvalue::OffsetOf(ty, _) => ty.has_opaques(),
                    Rvalue::Cast(op, ty) | Rvalue::Unsize(op, ty) | Rvalue::Repeat(op, ty) => {
                        ty.has_opaques() || operand_mentions_opaques(op)
                    }
                    Rvalue::Aggregate(crate::AggregateKind::Array(elem), ops) => {
                        elem.has_opaques() || ops.iter().any(operand_mentions_opaques)
                    }
                    _ => rvalue.operands().any(operand_mentions_opaques),
                }
            });
            let term_opaque = match &data.terminator.kind {
                TerminatorKind::Call {
                    generic_args, args, ..
                } => {
                    generic_args.iter().any(|a| a.has_opaques())
                        || args.iter().any(operand_mentions_opaques)
                }
                other => other.operands().any(operand_mentions_opaques),
            };
            stmt_opaque || term_opaque
        })
}

/// The MIR of `instance`: its function's with its generic arguments
/// substituted and its drops expanded, or a compiler-supplied callable method.
pub fn body_of<'b>(
    hir: &Hir,
    sigs: &Signatures,
    mir: &'b FileMir,
    instance: Instance,
) -> Cow<'b, Body> {
    if let Some(generated) = crate::coroutine::body_of(hir, sigs, mir, instance) {
        return Cow::Owned(
            instance_body(hir, sigs, &mir.discriminants, &generated, &[]).into_owned(),
        );
    }
    match mir.instance_body(&hir.items, sigs, instance) {
        Some((body, args)) => instance_body(hir, sigs, &mir.discriminants, body, args),
        None => {
            let mut body = builtin_shim(&hir.items, sigs, instance, mir.panic_strategy)
                .expect("instances have bodies");
            if mir.panic_strategy == crate::PanicStrategy::Unwind {
                expand_intrinsics(&hir.items, sigs, &mir.discriminants, &mut body);
                if body
                    .blocks
                    .values()
                    .any(|block| matches!(block.terminator.kind, TerminatorKind::Drop { .. }))
                {
                    expand_drops(&hir.items, sigs, &mut body);
                }
            }
            Cow::Owned(body)
        }
    }
}

/// The method of trait `lang` (a lang item's name) called `name`.
fn lang_method(items: &ItemTree, lang: &str, name: &str) -> Option<FunctionId> {
    let t = *items.lang_traits.get(&flux_intern::Symbol::intern(lang))?;
    items.traits[t].function(items, flux_intern::Symbol::intern(name))
}

/// Whether a callable's copy, call or address-formatting method has a
/// compiler-supplied body instead of an ordinary library impl.
pub fn is_builtin_shim(items: &ItemTree, instance: Instance) -> bool {
    if is_fn_shim(items, instance)
        || is_pointer_debug_shim(items, instance)
        || is_pointer_address_shim(items, instance)
    {
        return true;
    }
    // Function values and closures have compiler-supplied Clone bodies.
    if matches!(
        instance.args.first().map(|t| t.kind()),
        Some(TyKind::Closure(..) | TyKind::FnDef(_) | TyKind::FnPtr(_))
    ) && Some(instance.function) == lang_method(items, "clone", "clone")
    {
        return true;
    }
    false
}

/// Clone function values by copying and closures by cloning their captures.
fn builtin_shim(
    items: &ItemTree,
    sigs: &Signatures,
    instance: Instance,
    strategy: crate::PanicStrategy,
) -> Option<Body> {
    if !is_builtin_shim(items, instance) {
        return None;
    }
    if is_fn_shim(items, instance) {
        let mut body = fn_shim(items, sigs, instance);
        if strategy == crate::PanicStrategy::Unwind {
            mark_propagating_calls(&mut body);
        }
        return Some(body);
    }
    if is_pointer_debug_shim(items, instance) {
        let mut body = pointer_debug_shim(items, sigs, instance);
        if strategy == crate::PanicStrategy::Unwind {
            mark_propagating_calls(&mut body);
        }
        return Some(body);
    }
    if is_pointer_address_shim(items, instance) {
        return Some(pointer_address_shim(items, sigs, instance));
    }
    let ty = instance.args[0];
    let mut locals = flux_arena::Arena::new();
    let ret = locals.alloc(LocalDecl {
        ty,
        kind: LocalKind::Return,
    });
    let this = locals.alloc(LocalDecl {
        ty: Ty::new(TyKind::Ref(Mutability::Not, ty)),
        kind: LocalKind::Param,
    });
    let range = flux_syntax::TextRange::default();
    let mut blocks = flux_arena::Arena::new();
    let mut clone_calls = Vec::new();
    let mut cloned = Vec::new();
    if let TyKind::Closure(_, args) = ty.kind() {
        // Even a Copy capture may have an observable Clone implementation.
        for (index, &field) in flux_ty::ClosureArgs::split(args)
            .upvar_types()
            .iter()
            .enumerate()
        {
            let reference = locals.alloc(LocalDecl {
                ty: Ty::new(TyKind::Ref(Mutability::Not, field)),
                kind: LocalKind::Temp,
            });
            let destination = if strategy == crate::PanicStrategy::Unwind {
                let capture = locals.alloc(LocalDecl {
                    ty: field,
                    kind: LocalKind::Temp,
                });
                cloned.push(capture);
                Place::from(capture)
            } else {
                Place::from(ret).field(index as u32)
            };
            let call = blocks.alloc(BasicBlockData {
                statements: vec![Statement {
                    kind: StatementKind::Assign(
                        reference.into(),
                        Rvalue::Ref {
                            raw: false,
                            mutability: Mutability::Not,
                            place: Place::from(this).deref().field(index as u32),
                            two_phase: false,
                        },
                    ),
                    range,
                }],
                terminator: Terminator {
                    unwind: crate::UnwindAction::Unreachable,
                    kind: TerminatorKind::Call {
                        func: instance.function,
                        generic_args: Ty::list(&[field]),
                        args: vec![Operand::Move(reference.into())],
                        dest: destination,
                        target: Some(BasicBlock::from_raw(index as u32 + 1)),
                    },
                    range,
                },
            });
            if strategy == crate::PanicStrategy::Unwind {
                clone_calls.push(call);
            }
        }
        blocks.alloc(BasicBlockData {
            statements: if strategy == crate::PanicStrategy::Unwind {
                vec![Statement {
                    kind: StatementKind::Assign(
                        ret.into(),
                        Rvalue::Aggregate(
                            crate::AggregateKind::Closure,
                            cloned
                                .iter()
                                .map(|&local| Operand::Move(local.into()))
                                .collect(),
                        ),
                    ),
                    range,
                }]
            } else {
                Vec::new()
            },
            terminator: Terminator {
                unwind: crate::UnwindAction::Unreachable,
                kind: TerminatorKind::Return,
                range,
            },
        });
    } else {
        blocks.alloc(BasicBlockData {
            statements: vec![Statement {
                kind: StatementKind::Assign(
                    ret.into(),
                    Rvalue::Use(Operand::Copy(Place::from(this).deref())),
                ),
                range,
            }],
            terminator: Terminator {
                unwind: crate::UnwindAction::Unreachable,
                kind: TerminatorKind::Return,
                range,
            },
        });
    }
    if strategy == crate::PanicStrategy::Unwind && !clone_calls.is_empty() {
        use crate::UnwindAction;
        blocks[clone_calls[0]].terminator.unwind = UnwindAction::Continue;
        if clone_calls.len() > 1 {
            let mut cleanup = blocks.alloc(BasicBlockData {
                statements: Vec::new(),
                terminator: Terminator {
                    kind: TerminatorKind::UnwindResume,
                    unwind: UnwindAction::Unreachable,
                    range,
                },
            });
            for index in 0..clone_calls.len() - 1 {
                cleanup = blocks.alloc(BasicBlockData {
                    statements: Vec::new(),
                    terminator: Terminator {
                        kind: TerminatorKind::Drop {
                            place: cloned[index].into(),
                            target: cleanup,
                        },
                        unwind: UnwindAction::Terminate,
                        range,
                    },
                });
                blocks[clone_calls[index + 1]].terminator.unwind = UnwindAction::Cleanup(cleanup);
            }
        }
    }
    Some(Body {
        locals,
        call_regions: flux_arena::ArenaMap::new(),
        item_callees: Default::default(),
        item_reifications: Default::default(),
        operand_type_args: flux_arena::ArenaMap::new(),
        region_annotations: Vec::new(),
        region_relations: Vec::new(),
        blocks,
        param_count: 1,
        c_strings: Vec::new(),
        in_core: true,
        inherits_overflow_checks: false,
        live_drops: Vec::new(),
        init_errors: Vec::new(),
        upvars: None,
        capture_uses: Vec::new(),
        owner: None,
        constant_owner: None,
        promoted: Vec::new(),
        inline_constants: Vec::new(),
        bugs: Vec::new(),
        fn_spans: Default::default(),
    })
}

/// These adapters own neither their receiver nor arguments after the call starts.
fn mark_propagating_calls(body: &mut Body) {
    for data in body.blocks.values_mut() {
        if matches!(
            data.terminator.kind,
            TerminatorKind::Call { .. } | TerminatorKind::CallIndirect { .. }
        ) {
            data.terminator.unwind = crate::UnwindAction::Continue;
        }
    }
}

/// The private address method accepts only function pointers, not function items.
fn is_pointer_address_shim(items: &ItemTree, instance: Instance) -> bool {
    matches!(
        instance.args.first().map(|ty| ty.kind()),
        Some(TyKind::FnPtr(_))
    ) && Some(instance.function) == lang_method(items, "fn_ptr_trait", "addr")
}

fn pointer_address_shim(items: &ItemTree, sigs: &Signatures, instance: Instance) -> Body {
    let signature = flux_solve::traits::instance_sig(items, sigs, instance.function, instance.args);
    let mut locals = flux_arena::Arena::new();
    let ret = locals.alloc(LocalDecl {
        ty: signature.ret,
        kind: LocalKind::Return,
    });
    let pointer = locals.alloc(LocalDecl {
        ty: signature.params[0],
        kind: LocalKind::Param,
    });
    let range = flux_syntax::TextRange::default();
    let mut blocks = flux_arena::Arena::new();
    blocks.alloc(BasicBlockData {
        statements: vec![Statement {
            kind: StatementKind::Assign(
                ret.into(),
                Rvalue::Cast(Operand::Copy(pointer.into()), signature.ret),
            ),
            range,
        }],
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind: TerminatorKind::Return,
            range,
        },
    });
    Body {
        locals,
        blocks,
        param_count: 1,
        call_regions: Default::default(),
        item_callees: Default::default(),
        item_reifications: Default::default(),
        operand_type_args: Default::default(),
        region_annotations: Vec::new(),
        region_relations: Vec::new(),
        c_strings: Vec::new(),
        in_core: true,
        inherits_overflow_checks: false,
        live_drops: Vec::new(),
        init_errors: Vec::new(),
        upvars: None,
        capture_uses: Vec::new(),
        owner: None,
        constant_owner: None,
        promoted: Vec::new(),
        inline_constants: Vec::new(),
        bugs: Vec::new(),
        fn_spans: Default::default(),
    }
}

/// Pointer formatting observes only the address, never its signature values.
fn is_pointer_debug_shim(items: &ItemTree, instance: Instance) -> bool {
    matches!(
        instance.args.first().map(|ty| ty.kind()),
        Some(TyKind::FnPtr(_))
    ) && Some(instance.function) == lang_method(items, "Debug", "fmt")
}

fn pointer_debug_shim(items: &ItemTree, sigs: &Signatures, instance: Instance) -> Body {
    let signature = flux_solve::traits::instance_sig(items, sigs, instance.function, instance.args);
    let helper = items
        .functions
        .iter()
        .find_map(|(id, f)| {
            (items.is_core(f.loc.module)
                && items.modules[f.loc.module].name.as_str() == "fmt"
                && f.owner.is_none()
                && f.name.as_str() == "pointer_fmt_inner")
                .then_some(id)
        })
        .expect("core pointer formatter");
    let mut locals = flux_arena::Arena::new();
    let ret = locals.alloc(LocalDecl {
        ty: signature.ret,
        kind: LocalKind::Return,
    });
    let this = locals.alloc(LocalDecl {
        ty: signature.params[0],
        kind: LocalKind::Param,
    });
    let formatter = locals.alloc(LocalDecl {
        ty: signature.params[1],
        kind: LocalKind::Param,
    });
    let address = locals.alloc(LocalDecl {
        ty: Ty::int(flux_ty::IntTy::Usize),
        kind: LocalKind::Temp,
    });
    let range = flux_syntax::TextRange::default();
    let mut blocks = flux_arena::Arena::new();
    blocks.alloc(BasicBlockData {
        statements: vec![Statement {
            kind: StatementKind::Assign(
                address.into(),
                Rvalue::Cast(
                    Operand::Copy(Place::from(this).deref()),
                    Ty::int(flux_ty::IntTy::Usize),
                ),
            ),
            range,
        }],
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind: TerminatorKind::Call {
                func: helper,
                generic_args: &[],
                args: vec![
                    Operand::Copy(address.into()),
                    Operand::Move(formatter.into()),
                ],
                dest: ret.into(),
                target: Some(BasicBlock::from_raw(1)),
            },
            range,
        },
    });
    blocks.alloc(BasicBlockData {
        statements: Vec::new(),
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind: TerminatorKind::Return,
            range,
        },
    });
    Body {
        locals,
        blocks,
        param_count: 2,
        call_regions: Default::default(),
        item_callees: Default::default(),
        item_reifications: Default::default(),
        operand_type_args: Default::default(),
        region_annotations: Vec::new(),
        region_relations: Vec::new(),
        c_strings: Vec::new(),
        in_core: true,
        inherits_overflow_checks: false,
        live_drops: Vec::new(),
        init_errors: Vec::new(),
        upvars: None,
        capture_uses: Vec::new(),
        owner: None,
        constant_owner: None,
        promoted: Vec::new(),
        inline_constants: Vec::new(),
        bugs: Vec::new(),
        fn_spans: Default::default(),
    }
}

/// `PartialEq::eq` for arrays of `T` and `U`, with `instance`'s
/// arguments: `T::eq` of each pair of elements until one is false.
/// Whether `instance` is a `Fn`-family method of a function item or
/// pointer, which the compiler implements.
fn is_fn_shim(items: &ItemTree, instance: Instance) -> bool {
    crate::fn_method_kind(items, instance.function).is_some()
        && matches!(
            instance.args.first().map(|t| t.kind()),
            Some(TyKind::FnDef(_) | TyKind::FnPtr(_))
        )
}

/// `call`, `call_mut` or `call_once` of a function item or pointer: a
/// call of the function with the arguments taken out of their tuple.
fn fn_shim(items: &ItemTree, sigs: &Signatures, instance: Instance) -> Body {
    let kind = crate::fn_method_kind(items, instance.function).expect("a Fn-family method");
    let callee_ty = instance.args[0];
    let tuple = instance.args.get(1).copied().unwrap_or(Ty::UNIT);
    let sig = flux_solve::traits::instance_sig(items, sigs, instance.function, instance.args);
    let mut locals = flux_arena::Arena::new();
    let ret = locals.alloc(LocalDecl {
        ty: sig.ret,
        kind: LocalKind::Return,
    });
    let this_ty = match kind {
        flux_ty::ClosureKind::Fn => Ty::new(TyKind::Ref(Mutability::Not, callee_ty)),
        flux_ty::ClosureKind::FnMut => Ty::new(TyKind::Ref(Mutability::Mut, callee_ty)),
        flux_ty::ClosureKind::FnOnce => callee_ty,
    };
    let this = locals.alloc(LocalDecl {
        ty: this_ty,
        kind: LocalKind::Param,
    });
    let args_local = locals.alloc(LocalDecl {
        ty: tuple,
        kind: LocalKind::Param,
    });
    let count = match tuple.kind() {
        TyKind::Tuple(list) => list.len(),
        _ => 0,
    };
    let args: Vec<Operand> = (0..count)
        .map(|i| Operand::Move(Place::from(args_local).field(i as u32)))
        .collect();
    let range = flux_syntax::TextRange::default();
    let target = Some(BasicBlock::from_raw(1));
    let call = match callee_ty.kind() {
        TyKind::FnDef(def) => TerminatorKind::Call {
            func: def.function,
            generic_args: def.args,
            args,
            dest: ret.into(),
            target,
        },
        _ => {
            let pointer = match kind {
                flux_ty::ClosureKind::FnOnce => Place::from(this),
                _ => Place::from(this).deref(),
            };
            TerminatorKind::CallIndirect {
                callee: Operand::Copy(pointer),
                args,
                dest: ret.into(),
                target,
            }
        }
    };
    let mut blocks = flux_arena::Arena::new();
    blocks.alloc(BasicBlockData {
        statements: Vec::new(),
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind: call,
            range,
        },
    });
    blocks.alloc(BasicBlockData {
        statements: Vec::new(),
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind: TerminatorKind::Return,
            range,
        },
    });
    Body {
        locals,
        call_regions: flux_arena::ArenaMap::new(),
        item_callees: Default::default(),
        item_reifications: Default::default(),
        operand_type_args: flux_arena::ArenaMap::new(),
        region_annotations: Vec::new(),
        region_relations: Vec::new(),
        blocks,
        param_count: 2,
        c_strings: Vec::new(),
        in_core: false,
        inherits_overflow_checks: false,
        live_drops: Vec::new(),
        init_errors: Vec::new(),
        upvars: None,
        capture_uses: Vec::new(),
        owner: None,
        constant_owner: None,
        promoted: Vec::new(),
        inline_constants: Vec::new(),
        bugs: Vec::new(),
        fn_spans: Default::default(),
    }
}

/// The MIR of `instance`, of a function whose MIR is `body`: with its
/// generic arguments substituted and its drops expanded.
pub fn instance_body<'b>(
    hir: &Hir,
    sigs: &Signatures,
    discriminants: &crate::Discriminants,
    body: &'b Body,
    args: &[Ty],
) -> Cow<'b, Body> {
    let mut body = if args.is_empty() && !mentions_opaques(body) {
        Cow::Borrowed(body)
    } else {
        Cow::Owned(subst_body(hir, sigs, body, args))
    };
    let intrinsics = body.blocks.values().any(|data| {
        matches!(data.terminator.kind, TerminatorKind::Call { func, .. }
            if hir.items.functions[func].intrinsic.is_some())
    });
    if intrinsics {
        expand_intrinsics(&hir.items, sigs, discriminants, body.to_mut());
    }
    let drops = body.blocks.values().any(|data| match data.terminator.kind {
        TerminatorKind::Drop { .. } => true,
        TerminatorKind::Call { func, .. } => {
            hir.items.functions[func].intrinsic == Some(flux_hir::Intrinsic::DropInPlace)
        }
        _ => false,
    });
    if drops {
        expand_drops(&hir.items, sigs, body.to_mut());
    }
    body
}

/// Replaces each call of one of `core`'s intrinsics in `body`, whose
/// types are known, with what it does:
///
/// - `read(src)`: a copy of `*src`, which the caller will not drop;
/// - `write(dst, value)`: `*dst = value`, without dropping `*dst`;
/// - `uninit()`: nothing, its memory written before it is read;
/// - `is_copy::<T>()`: whether `T` is `Copy`;
/// - `size_of::<T>()`, `align_of::<T>()`: `T`'s size and alignment, as
///   rustc lays it out;
/// - `subslice(s, start, end)`, `subslice_mut(s, start, end)`:
///   `&s[start..end]`, unchecked;
/// - `slice_from_raw_parts(data, len)`: `data` as a pointer to an empty
///   array, unsized, then its first `len` elements, unchecked;
pub fn expand_intrinsics(
    items: &ItemTree,
    sigs: &Signatures,
    discriminants: &crate::Discriminants,
    body: &mut Body,
) {
    let layouts = crate::layout::Layouts::new(items, sigs, discriminants);
    expand_selected_intrinsics_with_layouts(items, sigs, &layouts, body, |_| true);
}

/// Expands intrinsics reusing a caller-owned layout cache.
pub fn expand_intrinsics_with_layouts(
    items: &ItemTree,
    sigs: &Signatures,
    layouts: &crate::layout::Layouts<'_>,
    body: &mut Body,
) {
    expand_selected_intrinsics_with_layouts(items, sigs, layouts, body, |_| true);
}

/// Expands only the intrinsics whose execution uses the native MIR lowering.
pub(crate) fn expand_execution_intrinsics(
    items: &ItemTree,
    sigs: &Signatures,
    discriminants: &crate::Discriminants,
    body: &mut Body,
) {
    let layouts = crate::layout::Layouts::new(items, sigs, discriminants);
    expand_selected_intrinsics_with_layouts(items, sigs, &layouts, body, |intrinsic| {
        matches!(
            intrinsic,
            flux_hir::Intrinsic::DropInPlace
                | flux_hir::Intrinsic::PtrWithAddr
                | flux_hir::Intrinsic::IsCopy
                | flux_hir::Intrinsic::SizeOfVal
                | flux_hir::Intrinsic::AlignOfVal
                | flux_hir::Intrinsic::DiscriminantValue
                | flux_hir::Intrinsic::SizedDispatch
        )
    });
}

fn expand_selected_intrinsics_with_layouts(
    items: &ItemTree,
    sigs: &Signatures,
    layouts: &crate::layout::Layouts<'_>,
    body: &mut Body,
    selected: impl Fn(flux_hir::Intrinsic) -> bool,
) {
    let unwinding = body.has_unwind();
    let mut intrinsic_blocks = Vec::new();
    let blocks: Vec<_> = body.blocks.iter().map(|(b, _)| b).collect();
    for block in blocks {
        let range = body.blocks[block].terminator.range;
        let TerminatorKind::Call {
            func,
            generic_args,
            args,
            dest,
            target,
        } = body.blocks[block].terminator.kind.clone()
        else {
            continue;
        };
        let data = &items.functions[func];
        let Some(intrinsic) = data.intrinsic.filter(|&intrinsic| selected(intrinsic)) else {
            continue;
        };
        if unwinding {
            intrinsic_blocks.push(block);
            // Only these operations can call Rust code. Instruction-like
            // intrinsics cannot unwind, including loads, atomics and casts.
            if !intrinsic.is_coroutine()
                && !matches!(
                    intrinsic,
                    flux_hir::Intrinsic::DropInPlace
                        | flux_hir::Intrinsic::BoxCallOnce
                        | flux_hir::Intrinsic::SizedDispatch
                )
            {
                body.blocks[block].terminator.unwind = crate::UnwindAction::Unreachable;
            }
        }
        if intrinsic.is_coroutine() {
            continue;
        }
        if intrinsic == flux_hir::Intrinsic::BoxCallOnce {
            if generic_args[1].is_dyn() {
                // Codegen calls the object's owning slot with its data pointer.
                continue;
            }
            let instance = box_call_once(items, generic_args);
            body.blocks[block].terminator.kind = TerminatorKind::Call {
                func: instance.function,
                generic_args: instance.args,
                args,
                dest,
                target,
            };
            continue;
        }
        if intrinsic == flux_hir::Intrinsic::SizedDispatch {
            // Collection rejects unresolved selectors. Keeping an unexpanded
            // inspection body intact avoids inventing an arbitrary branch.
            if let Ok(function) = flux_ty::sized_dispatch::select(sigs, func, generic_args) {
                body.blocks[block].terminator.kind = TerminatorKind::Call {
                    func: function,
                    generic_args,
                    args,
                    dest,
                    target,
                };
            }
            continue;
        }
        let goto = match target {
            Some(target) => TerminatorKind::Goto(target),
            None => TerminatorKind::Unreachable,
        };
        if matches!(
            intrinsic.name(),
            "__panic_catch"
                | "__black_box"
                | "__spin_loop"
                | "caller_location"
                | "ptr_metadata_word"
                | "ptr_with_metadata"
                | "ptr_is_null"
                | "read_unaligned"
                | "read_volatile"
                | "write_volatile"
                | "write_bytes"
                | "zeroed_maybe_uninit"
                | "transmute"
                | "copy"
                | "copy_nonoverlapping"
                | "fmaf32"
                | "fmaf64"
                | "va_start"
                | "va_arg"
        ) || intrinsic.is_neon()
            || intrinsic.is_x86()
            || intrinsic.is_integer_bit_operation()
            || intrinsic.is_float_unary()
            || atomic_intrinsic(intrinsic.name()).is_some()
        {
            // Code generation's: where the call is.
            continue;
        }
        if intrinsic == flux_hir::Intrinsic::PtrWithAddr {
            body.blocks[block].statements.push(Statement {
                kind: StatementKind::Assign(
                    dest,
                    Rvalue::WithAddr(args[0].clone(), args[1].clone()),
                ),
                range,
            });
            body.blocks[block].terminator.kind = goto;
            continue;
        }
        if intrinsic.name() == "unreachable_unchecked" {
            body.blocks[block].terminator.kind = TerminatorKind::Unreachable;
            continue;
        }
        if intrinsic.name() == "uninit" {
            // Nothing: its memory is written before it is read.
            body.blocks[block].terminator.kind = goto;
            continue;
        }
        // Of a trait object: through its vtable, code generation's.
        let arg_ty = generic_args.first().copied().unwrap_or(Ty::ERROR);
        let name = intrinsic.name();
        if (matches!(name, "size_of_val" | "align_of_val")
            && sigs.metadata(arg_ty) == flux_ty::Metadata::VTable)
            || (name == "drop_in_place" && arg_ty.is_dyn())
        {
            continue;
        }
        if name == "drop_in_place" {
            // Expanded with its exceptional continuation in expand_drops.
            continue;
        }
        // A reference argument, in a temporary to dereference.
        let pointer = |body: &mut Body, op: &Operand| -> Place {
            let ty = body.operand_ty(op, sigs);
            let temp = body.locals.alloc(LocalDecl {
                ty,
                kind: LocalKind::Temp,
            });
            body.blocks[block].statements.push(Statement {
                kind: StatementKind::Assign(temp.into(), Rvalue::Use(op.clone())),
                range,
            });
            Place::from(temp)
        };
        let (place, rvalue) = match (intrinsic.name(), args.as_slice()) {
            ("discriminant_is_signed", []) => (
                dest,
                Rvalue::Use(Operand::Const(Constant::Bool(
                    sigs.discriminant_ty(flux_solve::traits::normalize(items, sigs, &[], arg_ty))
                        .is_some_and(flux_ty::IntTy::is_signed),
                ))),
            ),
            ("discriminant_value", [value]) => {
                let Some(ty) =
                    sigs.discriminant_ty(flux_solve::traits::normalize(items, sigs, &[], arg_ty))
                else {
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(
                            dest,
                            Rvalue::Use(Operand::Const(Constant::Int {
                                bits: 0,
                                ty: flux_ty::IntTy::U128,
                            })),
                        ),
                        range,
                    });
                    body.blocks[block].terminator.kind = goto;
                    continue;
                };
                let value = pointer(body, value);
                let tag = body.locals.alloc(LocalDecl {
                    ty: Ty::int(ty),
                    kind: LocalKind::Temp,
                });
                body.blocks[block].statements.push(Statement {
                    kind: StatementKind::Assign(tag.into(), Rvalue::Discriminant(value.deref())),
                    range,
                });
                (
                    dest,
                    Rvalue::Cast(Operand::Copy(tag.into()), Ty::int(flux_ty::IntTy::U128)),
                )
            }
            ("is_copy", []) => {
                let ty = generic_args.first().copied().unwrap_or(Ty::ERROR);
                let copy = flux_solve::traits::is_copy(items, sigs, &[], ty);
                (dest, Rvalue::Use(Operand::Const(Constant::Bool(copy))))
            }
            ("needs_drop", []) => {
                let ty = generic_args.first().copied().unwrap_or(Ty::ERROR);
                let needs = flux_solve::traits::needs_drop(items, sigs, &[], ty);
                (dest, Rvalue::Use(Operand::Const(Constant::Bool(needs))))
            }
            (name @ ("size_of_val" | "align_of_val"), [ptr]) if sigs.is_unsized(arg_ty) => {
                let (prefix, stride, align) = layouts
                    .length_layout(arg_ty)
                    .expect("represented DST length layout");
                let usize = flux_ty::IntTy::Usize;
                let constant = |bits| {
                    Operand::Const(Constant::Int {
                        bits: bits as u128,
                        ty: usize,
                    })
                };
                if name == "align_of_val" {
                    (dest, Rvalue::Use(constant(align)))
                } else {
                    let ptr = pointer(body, ptr);
                    let len = body.locals.alloc(LocalDecl {
                        ty: Ty::int(usize),
                        kind: LocalKind::Temp,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(
                            len.into(),
                            Rvalue::Len {
                                place: ptr.deref(),
                                borrows: false,
                            },
                        ),
                        range,
                    });
                    let size = body.locals.alloc(LocalDecl {
                        ty: Ty::int(usize),
                        kind: LocalKind::Temp,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(
                            size.into(),
                            Rvalue::BinaryOp(
                                crate::BinOp::Mul,
                                Operand::Copy(len.into()),
                                constant(stride),
                            ),
                        ),
                        range,
                    });
                    let padded = body.locals.alloc(LocalDecl {
                        ty: Ty::int(usize),
                        kind: LocalKind::Temp,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(
                            padded.into(),
                            Rvalue::BinaryOp(
                                crate::BinOp::Add,
                                Operand::Copy(size.into()),
                                constant(prefix + align - 1),
                            ),
                        ),
                        range,
                    });
                    (
                        dest,
                        Rvalue::BinaryOp(
                            crate::BinOp::BitAnd,
                            Operand::Copy(padded.into()),
                            constant(!(align - 1)),
                        ),
                    )
                }
            }
            (name @ ("size_of_val" | "align_of_val"), [_]) => {
                let layout = layouts.of(arg_ty);
                let value = if name == "size_of_val" {
                    layout.size
                } else {
                    layout.align
                };
                let constant = Constant::Int {
                    bits: u128::from(value),
                    ty: flux_ty::IntTy::Usize,
                };
                (dest, Rvalue::Use(Operand::Const(constant)))
            }
            ("type_id", []) => {
                let bits = flux_solve::type_identity::of(items, sigs, arg_ty)
                    .expect("monomorphized type identity");
                (
                    dest,
                    Rvalue::Use(Operand::Const(Constant::Int {
                        bits,
                        ty: flux_ty::IntTy::U128,
                    })),
                )
            }
            ("type_name", []) => {
                // A static string, independent of values or borrows of T.
                // The public API promises a diagnostic description, not a
                // unique name or rustc's exact formatting.
                let name = arg_ty.to_string();
                let bytes = name
                    .bytes()
                    .map(|b| crate::eval::Value::Int {
                        bits: u128::from(b),
                        ty: flux_ty::IntTy::U8,
                    })
                    .collect();
                let index = body.promoted.len() as u32;
                body.promoted.push(crate::eval::Value::Aggregate(bytes));
                (
                    dest,
                    Rvalue::Use(Operand::Const(Constant::Promoted {
                        index,
                        ty: Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)),
                    })),
                )
            }
            (name @ ("size_of" | "align_of"), []) => {
                let ty = generic_args.first().copied().unwrap_or(Ty::ERROR);
                let layout = layouts.of(ty);
                let value = if name == "size_of" {
                    layout.size
                } else {
                    layout.align
                };
                let constant = Constant::Int {
                    bits: u128::from(value),
                    ty: flux_ty::IntTy::Usize,
                };
                (dest, Rvalue::Use(Operand::Const(constant)))
            }
            (
                name @ ("ptr_add"
                | "ptr_sub"
                | "ptr_offset"
                | "ptr_byte_add"
                | "ptr_byte_sub"
                | "ptr_wrapping_byte_offset"
                | "ptr_offset_from"),
                [ptr, arg],
            ) => {
                let ty = body.place_ty(&dest, sigs);
                let data_ty = body.operand_ty(ptr, sigs);
                let mut temp = |ty, value| {
                    let local = body.locals.alloc(LocalDecl {
                        ty,
                        kind: LocalKind::Temp,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(local.into(), value),
                        range,
                    });
                    Operand::Move(local.into())
                };
                if name == "ptr_offset_from" {
                    let int_ty = Ty::int(flux_ty::IntTy::Isize);
                    let address = temp(int_ty, Rvalue::Cast(ptr.clone(), int_ty));
                    let origin = temp(int_ty, Rvalue::Cast(arg.clone(), int_ty));
                    let bytes = temp(int_ty, Rvalue::BinaryOp(crate::BinOp::Sub, address, origin));
                    let size = Operand::Const(Constant::Int {
                        bits: u128::from(layouts.of(arg_ty).size),
                        ty: flux_ty::IntTy::Isize,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(
                            dest,
                            Rvalue::BinaryOp(crate::BinOp::Div, bytes, size),
                        ),
                        range,
                    });
                    body.blocks[block].terminator.kind = goto;
                    continue;
                }
                let bytewise = matches!(
                    name,
                    "ptr_byte_add" | "ptr_byte_sub" | "ptr_wrapping_byte_offset"
                );
                let usize_ty = Ty::int(flux_ty::IntTy::Usize);
                let count = temp(usize_ty, Rvalue::Cast(arg.clone(), usize_ty));
                let size = Operand::Const(Constant::Int {
                    bits: if bytewise {
                        1
                    } else {
                        u128::from(layouts.of(arg_ty).size)
                    },
                    ty: flux_ty::IntTy::Usize,
                });
                let bytes = temp(usize_ty, Rvalue::BinaryOp(crate::BinOp::Mul, count, size));
                let op = if matches!(name, "ptr_sub" | "ptr_byte_sub") {
                    crate::BinOp::Sub
                } else {
                    crate::BinOp::Add
                };
                let value = if bytewise {
                    // Address arithmetic reads only the thin data pointer. Casting
                    // a wide pointer straight to usize would retain metadata leaves.
                    let thin = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(flux_ty::IntTy::U8));
                    let data = temp(thin, Rvalue::Cast(ptr.clone(), thin));
                    let address = temp(usize_ty, Rvalue::Cast(data, usize_ty));
                    let address = temp(usize_ty, Rvalue::BinaryOp(op, address, bytes));
                    Rvalue::WithAddr(ptr.clone(), address)
                } else {
                    let moved = temp(data_ty, Rvalue::BinaryOp(op, ptr.clone(), bytes));
                    Rvalue::Cast(moved, ty)
                };
                (dest, value)
            }
            ("read", [src]) => {
                let src = pointer(body, src);
                (dest, Rvalue::Use(Operand::Copy(src.deref())))
            }
            ("raw_slice_len", [ptr]) => {
                let ptr = pointer(body, ptr);
                (
                    dest,
                    Rvalue::Len {
                        place: ptr.deref(),
                        borrows: false,
                    },
                )
            }
            ("write", [dst, value]) => {
                let dst = pointer(body, dst);
                (dst.deref(), Rvalue::Use(value.clone()))
            }
            ("subslice" | "subslice_mut", [slice, start, end]) => (
                dest,
                Rvalue::Subslice {
                    slice: slice.clone(),
                    start: start.clone(),
                    end: end.clone(),
                },
            ),
            // `data` as a pointer to an empty array, unsized, as a
            // reference, then its first `len` elements.
            (
                "slice_from_raw_parts"
                | "slice_from_raw_parts_mut"
                | "raw_slice_from_parts"
                | "raw_slice_from_parts_mut",
                [data, len],
            ) => {
                let slice_ref = body.place_ty(&dest, sigs);
                let (m, elem) = match slice_ref.kind() {
                    TyKind::Ref(m, slice) => (m, slice.sequence_elem().unwrap_or(Ty::ERROR)),
                    TyKind::RawPtr(m, slice) => (m, slice.sequence_elem().unwrap_or(Ty::ERROR)),
                    _ => (Mutability::Not, Ty::ERROR),
                };
                let temp = |body: &mut Body, ty: Ty, rvalue: Rvalue| -> Operand {
                    let local = body.locals.alloc(LocalDecl {
                        ty,
                        kind: LocalKind::Temp,
                    });
                    body.blocks[block].statements.push(Statement {
                        kind: StatementKind::Assign(local.into(), rvalue),
                        range,
                    });
                    Operand::Move(local.into())
                };
                let array = Ty::new(TyKind::RawPtr(m, Ty::array(elem, 0)));
                let raw_slice = Ty::new(TyKind::RawPtr(m, Ty::new(TyKind::Slice(elem))));
                let array_ptr = temp(body, array, Rvalue::Cast(data.clone(), array));
                let raw = temp(body, raw_slice, Rvalue::Unsize(array_ptr, raw_slice));
                let empty = temp(body, slice_ref, Rvalue::Cast(raw, slice_ref));
                let zero = Operand::Const(Constant::Int {
                    bits: 0,
                    ty: flux_ty::IntTy::Usize,
                });
                (
                    dest,
                    Rvalue::Subslice {
                        slice: empty,
                        start: zero,
                        end: len.clone(),
                    },
                )
            }
            _ => unreachable!("`core`'s intrinsics are these"),
        };
        let data = &mut body.blocks[block];
        data.statements.push(Statement {
            kind: StatementKind::Assign(place, rvalue),
            range,
        });
        data.terminator.kind = goto;
    }
    if unwinding {
        for block in intrinsic_blocks {
            if !matches!(
                body.blocks[block].terminator.kind,
                TerminatorKind::Call { .. } | TerminatorKind::CallIndirect { .. }
            ) {
                body.call_regions.remove(block);
                body.fn_spans.remove(&block);
            }
        }
        body.discard_unreachable();
    }
}

/// `Drop::drop`.
fn drop_fn(items: &ItemTree) -> Option<FunctionId> {
    let drop = flux_intern::sym::drop;
    let t = *items.lang_traits.get(&drop)?;
    items.traits[t].function(items, drop)
}

fn dynamic_drop_fn(items: &ItemTree) -> FunctionId {
    items
        .functions
        .iter()
        .find_map(|(id, data)| {
            (data.intrinsic == Some(flux_hir::Intrinsic::DropInPlace)).then_some(id)
        })
        .expect("embedded drop_in_place intrinsic")
}

/// What dropping a value runs: its `Drop` impls, the parts of it whose
/// types have one, in the order dropping it runs them.
enum Glue {
    /// A complete child value, including its destructor and owned fields.
    Value(Vec<Glue>),
    /// `Drop::drop(&mut place)`, for a `place` of type `ty`.
    Drop(Place, Ty),
    /// The terminal object's full destructor through its vtable.
    Dynamic(Place, Ty),
    /// `drop_in_place::<ty>(&raw mut place)`, which holds the glue of a `ty`.
    Shared(Place, Ty),
    /// Move the whole unaligned field before invoking its destructor.
    Unaligned(Place, Ty),
    /// For an enum at `place`, the glue of the variant it holds.
    Variants(Place, StructId, Vec<Vec<Glue>>),
    /// For an array of `len` elements, the glue of each, in order, at
    /// places indexed by `index`, a stand-in for the loop's counter.
    Elements {
        index: Local,
        len: GlueLen,
        glue: Vec<Glue>,
    },
}

enum GlueLen {
    Constant(u64),
    Slice(Place),
}

/// The length of an array in a monomorphized body, `len`, which is known.
pub(crate) fn mono_len(len: Ty) -> u64 {
    len.as_usize()
        .expect("arrays' lengths are known once monomorphized")
}

/// The stand-in for the counter of the `depth`th loop over an array's
/// elements: a local no body has.
fn element_index(depth: usize) -> Local {
    Local::from_raw(u32::MAX - depth as u32)
}

/// The parts of a value that its destructor visits after its own `Drop` call.
enum DropContents {
    None,
    Dynamic,
    Fields { types: &'static [Ty], packed: bool },
    Variants(StructId, Vec<&'static [Ty]>),
    Array(Ty, u64),
    Slice(Ty),
}

fn drop_contents(items: &ItemTree, sigs: &Signatures, ty: Ty) -> (bool, DropContents) {
    let fields = |packed| DropContents::Fields {
        types: flux_solve::fields(sigs, ty).unwrap_or_default(),
        packed,
    };
    match ty.kind() {
        TyKind::Dynamic(_) => (false, DropContents::Dynamic),
        TyKind::Adt(adt, _) if flux_solve::is_lang_struct(items, adt.strukt, "manually_drop") => {
            (false, DropContents::None)
        }
        TyKind::Adt(adt, _) => {
            let has_drop = flux_solve::traits::drop_impl(items, sigs, adt.strukt).is_some();
            let contents = if sigs.unions.contains(&adt.strukt) {
                DropContents::None
            } else if let Some(variants) = flux_solve::variants(sigs, ty) {
                DropContents::Variants(adt.strukt, variants)
            } else {
                fields(items.structs[adt.strukt].repr_pack.is_some())
            };
            (has_drop, contents)
        }
        TyKind::Tuple(_) | TyKind::Closure(..) => (false, fields(false)),
        TyKind::Array(elem, len) => (false, DropContents::Array(elem, mono_len(len))),
        TyKind::Slice(elem) => (false, DropContents::Slice(elem)),
        _ => (false, DropContents::None),
    }
}

/// Whether a type needs drop glue, without building MIR places.
fn has_drop_glue(items: &ItemTree, sigs: &Signatures, ty: Ty) -> bool {
    let (has_drop, contents) = drop_contents(items, sigs, ty);
    has_drop
        || match contents {
            DropContents::None => false,
            DropContents::Dynamic => true,
            DropContents::Fields { types, .. } => {
                types.iter().any(|&field| has_drop_glue(items, sigs, field))
            }
            DropContents::Variants(_, variants) => variants
                .into_iter()
                .flatten()
                .any(|&field| has_drop_glue(items, sigs, field)),
            DropContents::Array(elem, len) => len > 0 && has_drop_glue(items, sigs, elem),
            DropContents::Slice(elem) => has_drop_glue(items, sigs, elem),
        }
}

/// How many calls a drop may make where it stands. One that makes more calls
/// the `drop_in_place` of its type.
///
/// Glue where it stands is repeated for every drop of a type. While
/// unwinding is possible it is also repeated in each cleanup, once for each
/// value around it: a value nested `n` deep would be expanded `2^n` times.
/// Two calls keep the glue of a `Vec` or of a pair of boxes where it stands.
const INLINE_DROP_CALLS: usize = 2;

/// `core::ptr::drop_in_place`, if a drop of a `ty` calls it rather than
/// the destructors of the parts of the value.
///
/// This depends on the type only: the collector asks it for a drop before the
/// drop is expanded.
fn shared_glue(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Option<FunctionId> {
    if ty.is_dyn() || inline_drop_calls(items, sigs, ty) <= INLINE_DROP_CALLS {
        return None;
    }
    flux_ty::objects::drop_in_place(items)
}

/// The calls in the glue of a `ty`, where a part with shared glue is one
/// call. Counting stops above [`INLINE_DROP_CALLS`].
fn inline_drop_calls(items: &ItemTree, sigs: &Signatures, ty: Ty) -> usize {
    let parts = |types: &mut dyn Iterator<Item = Ty>| {
        let mut calls = 0;
        for ty in types {
            calls += match inline_drop_calls(items, sigs, ty) {
                calls if calls > INLINE_DROP_CALLS => 1,
                calls => calls,
            };
            if calls > INLINE_DROP_CALLS {
                break;
            }
        }
        calls
    };
    let (has_drop, contents) = drop_contents(items, sigs, ty);
    usize::from(has_drop)
        + match contents {
            DropContents::None => 0,
            DropContents::Dynamic => 1,
            DropContents::Fields { types, .. } => parts(&mut types.iter().copied()),
            DropContents::Variants(_, variants) => {
                parts(&mut variants.into_iter().flatten().copied())
            }
            DropContents::Array(_, 0) => 0,
            // A loop over the elements is not small.
            DropContents::Array(elem, _) | DropContents::Slice(elem) => {
                if has_drop_glue(items, sigs, elem) {
                    INLINE_DROP_CALLS + 1
                } else {
                    0
                }
            }
        }
}

// Unwind glue retains each child's exception boundary. The const parameter
// keeps abort glue flat without allocating vectors for individual children.
fn child_glue<const GROUPED: bool>(
    items: &ItemTree,
    sigs: &Signatures,
    place: Place,
    ty: Ty,
    out: &mut Vec<Glue>,
) {
    if shared_glue(items, sigs, ty).is_some() {
        out.push(Glue::Shared(place, ty));
    } else if GROUPED {
        let mut glue = Vec::new();
        drop_glue_inner::<true>(items, sigs, place, ty, &mut glue);
        if !glue.is_empty() {
            out.push(Glue::Value(glue));
        }
    } else {
        drop_glue_inner::<false>(items, sigs, place, ty, out);
    }
}

/// The glue of a `ty` at `place`: a struct's own `Drop` impl, then its
/// fields', in order; an enum's, then the fields' of the variant it
/// holds.
fn drop_glue_inner<const GROUPED: bool>(
    items: &ItemTree,
    sigs: &Signatures,
    place: Place,
    ty: Ty,
    out: &mut Vec<Glue>,
) {
    let (has_drop, contents) = drop_contents(items, sigs, ty);
    if has_drop {
        out.push(Glue::Drop(place.clone(), ty));
    }
    match contents {
        DropContents::None => {}
        DropContents::Dynamic => out.push(Glue::Dynamic(place, ty)),
        DropContents::Variants(strukt, variants) => {
            let glue: Vec<Vec<Glue>> = variants
                .into_iter()
                .enumerate()
                .map(|(v, fields)| {
                    let mut glue = Vec::new();
                    let variant = place.downcast(v as u32);
                    for (i, &field) in fields.iter().enumerate() {
                        child_glue::<GROUPED>(
                            items,
                            sigs,
                            variant.field(i as u32),
                            field,
                            &mut glue,
                        );
                    }
                    glue
                })
                .collect();
            if glue.iter().any(|g| !g.is_empty()) {
                out.push(Glue::Variants(place, strukt, glue));
            }
        }
        DropContents::Array(elem, len) => {
            let depth = place.index_locals().count();
            let index = element_index(depth);
            let mut glue = Vec::new();
            child_glue::<GROUPED>(items, sigs, place.index(index), elem, &mut glue);
            if !glue.is_empty() && len > 0 {
                out.push(Glue::Elements {
                    index,
                    len: GlueLen::Constant(len),
                    glue,
                });
            }
        }
        DropContents::Slice(elem) => {
            let index = element_index(place.index_locals().count());
            let mut glue = Vec::new();
            child_glue::<GROUPED>(items, sigs, place.index(index), elem, &mut glue);
            if !glue.is_empty() {
                out.push(Glue::Elements {
                    index,
                    len: GlueLen::Slice(place),
                    glue,
                });
            }
        }
        DropContents::Fields { types, packed } => {
            for (i, &field) in types.iter().enumerate() {
                let field_place = place.field(i as u32);
                if packed {
                    if has_drop_glue(items, sigs, field) {
                        out.push(Glue::Unaligned(field_place, field));
                    }
                } else {
                    child_glue::<GROUPED>(items, sigs, field_place, field, out);
                }
            }
        }
    }
}

/// Replaces each drop in `body`, whose types are known, with its drop
/// glue: `Drop::drop(&mut place)` for each part that has a `Drop` impl,
/// and for enums, a test of the variant they hold. Also expands `drop_in_place`
/// intrinsics, except those of trait objects. Exceptional MIR preserves value
/// boundaries.
pub fn expand_drops(items: &ItemTree, sigs: &Signatures, body: &mut Body) {
    crate::variants::simplify(items, sigs, body);
    unwind::expand_drops(items, sigs, body);
}

/// The glue of a drop of `place`. With `in_place`, the drop stands for a call
/// of the `drop_in_place` intrinsic, whose caller holds the glue that other
/// drops of a `ty` share.
fn drop_place_glue<const GROUPED: bool>(
    items: &ItemTree,
    sigs: &Signatures,
    body: &Body,
    place: Place,
    ty: Ty,
    in_place: bool,
) -> Vec<Glue> {
    if crate::alignment::packing(items, sigs, body, &place).is_some() {
        // A partial move can leave an unaligned field as the root of a drop.
        return if has_drop_glue(items, sigs, ty) {
            vec![Glue::Unaligned(place, ty)]
        } else {
            Vec::new()
        };
    }
    if !in_place && shared_glue(items, sigs, ty).is_some() {
        return vec![Glue::Shared(place, ty)];
    }
    let mut glue = Vec::new();
    drop_glue_inner::<GROUPED>(items, sigs, place, ty, &mut glue);
    glue
}

impl Glue {
    /// The glue with the places indexed by `from` indexed by `to`.
    fn reindex(&self, from: Local, to: Local) -> Glue {
        let place = |p: &Place| Place {
            local: p.local,
            projection: crate::Projection::from_exact_iter(p.projection.iter().map(|&e| match e {
                crate::ProjectionElem::Index(l) if l == from => crate::ProjectionElem::Index(to),
                e => e,
            })),
        };
        match self {
            Glue::Value(glue) => Glue::Value(glue.iter().map(|g| g.reindex(from, to)).collect()),
            Glue::Drop(p, ty) => Glue::Drop(place(p), *ty),
            Glue::Dynamic(p, ty) => Glue::Dynamic(place(p), *ty),
            Glue::Shared(p, ty) => Glue::Shared(place(p), *ty),
            Glue::Unaligned(p, ty) => Glue::Unaligned(place(p), *ty),
            Glue::Variants(p, strukt, variants) => Glue::Variants(
                place(p),
                *strukt,
                variants
                    .iter()
                    .map(|v| v.iter().map(|g| g.reindex(from, to)).collect())
                    .collect(),
            ),
            Glue::Elements { index, len, glue } => Glue::Elements {
                index: *index,
                len: match len {
                    GlueLen::Constant(len) => GlueLen::Constant(*len),
                    GlueLen::Slice(p) => GlueLen::Slice(place(p)),
                },
                glue: glue.iter().map(|g| g.reindex(from, to)).collect(),
            },
        }
    }
}

/// `f::<A, B>` as rustc writes an instance in messages, with types
/// nested more than nine deep written `_`.
fn instance_name(hir: &Hir, instance: Instance) -> String {
    let name = hir
        .items
        .function_path(&hir.items.functions[instance.function]);
    let args: Vec<String> = instance.args.iter().map(|&a| truncated(a, 9)).collect();
    format!("{name}::<{}>", args.join(", "))
}

fn truncated(ty: Ty, depth: u32) -> String {
    if depth == 0 {
        return "_".to_owned();
    }
    match ty.kind() {
        TyKind::Tuple(elements) if !elements.is_empty() => {
            let elements: Vec<String> = elements.iter().map(|&e| truncated(e, depth - 1)).collect();
            if elements.len() == 1 {
                format!("({},)", elements[0])
            } else {
                format!("({})", elements.join(", "))
            }
        }
        TyKind::Adt(adt, args) if !args.is_empty() => {
            let args: Vec<String> = args.iter().map(|&a| truncated(a, depth - 1)).collect();
            format!("{}<{}>", adt.name, args.join(", "))
        }
        _ => ty.to_string(),
    }
}

/// `body`, of a generic function, with generic arguments `args`
/// substituted for its parameters.
pub fn subst_body(hir: &Hir, sigs: &Signatures, body: &Body, args: &[Ty]) -> Body {
    map_body_types(
        body,
        &|ty| flux_solve::traits::instance_ty(&hir.items, sigs, ty, args),
        &|instance| flux_solve::traits::resolve_instance(&hir.items, sigs, instance),
    )
}

/// Substitutes a library template while retaining its unresolved projections.
/// Symbolic reachability has no concrete instance with which to select impls.
/// Concrete monomorphization must continue to use [`subst_body`].
pub fn subst_template(body: &Body, args: &[Ty]) -> Body {
    map_body_types(body, &|ty| ty.subst(args), &|instance| instance)
}

pub(crate) fn map_body_types(
    body: &Body,
    subst: &impl Fn(Ty) -> Ty,
    resolve: &impl Fn(Instance) -> Instance,
) -> Body {
    let mut body = body.clone();
    for constant in &mut body.inline_constants {
        *constant = map_body_types(constant, subst, resolve);
    }
    for value in &mut body.promoted {
        *value = value.map_types_and_functions(subst, &|instance| {
            resolve(Instance {
                function: instance.function,
                args: Ty::list(
                    &instance
                        .args
                        .iter()
                        .map(|&ty| subst(ty))
                        .collect::<Vec<_>>(),
                ),
            })
        });
    }
    for local in body.locals.values_mut() {
        local.ty = subst(local.ty);
    }
    let operand = |op: &mut Operand| {
        if let Operand::Const(
            Constant::FnItem(ty) | Constant::Promoted { ty, .. } | Constant::Inline { ty, .. },
        ) = op
        {
            *ty = subst(*ty);
        }
        if let Operand::Const(Constant::TyConst { value, ty }) = *op {
            *op = Operand::Const(Constant::of_ty_const(subst(value), subst(ty)));
        }
        if let Operand::Const(
            Constant::Item {
                ty,
                args: item_args,
                ..
            }
            | Constant::ItemRef {
                ty,
                args: item_args,
                ..
            }
            | Constant::Fn {
                ty,
                args: item_args,
                ..
            },
        ) = op
        {
            *ty = subst(*ty);
            *item_args = Ty::list(&item_args.iter().map(|&a| subst(a)).collect::<Vec<_>>());
        }
    };
    for data in body.blocks.values_mut() {
        for statement in &mut data.statements {
            let StatementKind::Assign(_, rvalue) = &mut statement.kind else {
                continue;
            };
            match rvalue {
                Rvalue::OffsetOf(ty, _) => *ty = subst(*ty),
                Rvalue::Use(op) | Rvalue::UnaryOp(_, op) => operand(op),
                Rvalue::Cast(op, ty) => {
                    operand(op);
                    *ty = subst(*ty);
                }
                Rvalue::WithAddr(l, r) | Rvalue::BinaryOp(_, l, r) => {
                    operand(l);
                    operand(r);
                }
                Rvalue::InlineAsm { inputs, .. } => inputs.iter_mut().for_each(operand),
                Rvalue::Aggregate(kind, ops) => {
                    if let crate::AggregateKind::Array(elem) = kind {
                        *elem = subst(*elem);
                    }
                    ops.iter_mut().for_each(operand)
                }
                Rvalue::Repeat(op, count) => {
                    operand(op);
                    *count = subst(*count);
                }
                Rvalue::Unsize(op, ty) => {
                    operand(op);
                    *ty = subst(*ty);
                }
                Rvalue::Subslice { slice, start, end } => {
                    operand(slice);
                    operand(start);
                    operand(end);
                }
                Rvalue::Ref { .. }
                | Rvalue::Discriminant(_)
                | Rvalue::DiscriminantForDrop(_)
                | Rvalue::Len { .. } => {}
            }
        }
        match &mut data.terminator.kind {
            TerminatorKind::Call {
                generic_args,
                args: call_args,
                ..
            } => {
                let list: Vec<Ty> = generic_args.iter().map(|&a| subst(a)).collect();
                *generic_args = Ty::list(&list);
                call_args.iter_mut().for_each(operand);
            }
            TerminatorKind::CallIndirect {
                callee,
                args: call_args,
                ..
            } => {
                operand(callee);
                call_args.iter_mut().for_each(operand);
            }
            TerminatorKind::SwitchInt { discr, .. } => operand(discr),
            TerminatorKind::Assert { cond, msg, .. } => {
                operand(cond);
                match msg {
                    AssertMessage::DivisionByZero(a) | AssertMessage::RemainderByZero(a) => {
                        operand(a)
                    }
                    AssertMessage::DivisionOverflow(a, b)
                    | AssertMessage::RemainderOverflow(a, b)
                    | AssertMessage::BoundsCheck { len: a, index: b } => {
                        operand(a);
                        operand(b);
                    }
                }
            }
            TerminatorKind::Goto(_)
            | TerminatorKind::Drop { .. }
            | TerminatorKind::Return
            | TerminatorKind::UnwindResume
            | TerminatorKind::UnwindTerminate
            | TerminatorKind::Unreachable => {}
        }
    }
    body
}

/// The one machine scalar represented by a bounded volatile operation.
/// Enum, aggregate and fat-pointer accesses are not silently decomposed.
pub fn volatile_scalar(sigs: &Signatures, mut ty: Ty) -> Option<Ty> {
    for _ in 0..128 {
        match ty.kind() {
            TyKind::Int(int) if int.bits() <= 64 => return Some(ty),
            TyKind::Bool | TyKind::Char | TyKind::Float(_) | TyKind::FnPtr(_) => return Some(ty),
            TyKind::RawPtr(_, pointee) | TyKind::Ref(_, pointee) if !sigs.is_unsized(pointee) => {
                return Some(ty);
            }
            TyKind::Tuple([]) => return Some(Ty::UNIT),
            TyKind::Adt(..) if flux_solve::variants(sigs, ty).is_none() => {
                let fields = flux_solve::fields(sigs, ty)?;
                match fields {
                    [] => return Some(Ty::UNIT),
                    [field] => ty = *field,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    None
}

/// Scalar storage identity for the private native atomic bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicWord {
    Usize,
    U8,
    U16,
    U32,
    Ptr,
}

/// Exact bridge names and fixed valid orderings; no runtime ordering crosses this boundary.
pub fn atomic_intrinsic(name: &str) -> Option<(&str, &str, AtomicWord)> {
    let (rest, word) = if let Some(rest) = name.strip_prefix("__atomic_usize_") {
        (rest, AtomicWord::Usize)
    } else if let Some(rest) = name.strip_prefix("__atomic_u8_") {
        (rest, AtomicWord::U8)
    } else if let Some(rest) = name.strip_prefix("__atomic_u16_") {
        (rest, AtomicWord::U16)
    } else if let Some(rest) = name.strip_prefix("__atomic_u32_") {
        (rest, AtomicWord::U32)
    } else {
        (name.strip_prefix("__atomic_ptr_")?, AtomicWord::Ptr)
    };
    let (op, order) = rest.split_once('_')?;
    let valid = match op {
        "load" => matches!(order, "relaxed" | "acquire" | "seqcst"),
        "store" => matches!(order, "relaxed" | "release" | "seqcst"),
        "add" | "sub" | "cas" => matches!(
            order,
            "relaxed" | "acquire" | "release" | "acqrel" | "seqcst"
        ),
        "fence" => matches!(order, "acquire" | "release" | "acqrel" | "seqcst"),
        _ => false,
    };
    let valid = valid
        && match word {
            AtomicWord::Usize => true,
            AtomicWord::U8 => matches!(op, "load" | "store" | "cas"),
            AtomicWord::U16 => matches!(op, "load" | "store" | "cas"),
            AtomicWord::U32 => matches!(op, "load" | "store" | "add" | "cas"),
            AtomicWord::Ptr => matches!(op, "load" | "store" | "cas"),
        };
    valid.then_some((op, order, word))
}

fn valid_atomic_signature(op: &str, word: AtomicWord, args: &[Ty], sig: &flux_ty::FnSig) -> bool {
    if op == "fence" {
        return word == AtomicWord::Usize
            && args.is_empty()
            && sig.params.is_empty()
            && sig.ret == Ty::UNIT;
    }
    let word = match word {
        AtomicWord::Usize => Ty::int(flux_ty::IntTy::Usize),
        AtomicWord::U8 if matches!(op, "load" | "store" | "cas") => Ty::int(flux_ty::IntTy::U8),
        AtomicWord::U16 if matches!(op, "load" | "store" | "cas") => Ty::int(flux_ty::IntTy::U16),
        AtomicWord::U32 if matches!(op, "load" | "store" | "add" | "cas") => {
            Ty::int(flux_ty::IntTy::U32)
        }
        AtomicWord::Ptr if matches!(op, "load" | "store" | "cas") => {
            let Some(&ty) = args.first() else {
                return false;
            };
            if !matches!(ty.kind(), TyKind::RawPtr(Mutability::Mut, pointee) if !pointee.is_unsized() && !pointee.has_params())
            {
                return false;
            }
            ty
        }
        _ => return false,
    };
    let ptr = Ty::raw_ptr(
        if op == "load" {
            Mutability::Not
        } else {
            Mutability::Mut
        },
        word,
    );
    let params: &[Ty] = match op {
        "load" => &[ptr],
        "store" | "add" | "sub" => &[ptr, word],
        "cas" => &[ptr, word, word],
        _ => return false,
    };
    args == [word]
        && sig.params.as_ref() == params
        && sig.ret == if op == "store" { Ty::UNIT } else { word }
}

#[cfg(test)]
mod const_pointer_tests {
    #[test]
    fn recursive_fields_can_introduce_function_addresses_after_substitution() {
        let (_, _, hir) = flux_hir::lower_text(
            "pointer_storage.rs",
            "
            trait Data { type Out; }
            struct Start;
            struct Next<T>(T);
            impl Data for Start { type Out = u32; }
            impl<T> Data for Next<T> { type Out = fn() -> u32; }
            struct Link<T:Data> { data:T::Out, next:*const Link<Next<T>> }
            fn pointer_storage_probe(_:Link<Start>) {} fn main() {}",
        );
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let (probe, _) = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "pointer_storage_probe")
            .unwrap();
        assert!(super::may_contain_function_address(
            &hir.items,
            &typed.sigs,
            typed.sigs.fns[probe].params[0]
        ));
        assert!(!super::may_contain_function_address(
            &hir.items,
            &typed.sigs,
            flux_ty::Ty::new(flux_ty::TyKind::Int(flux_ty::IntTy::U32))
        ));
    }
}

#[cfg(test)]
mod atomic_tests {
    use super::*;

    #[test]
    fn pointer_bridge_requires_exact_thin_mutable_pointer_signatures() {
        let u8_ = Ty::int(flux_ty::IntTy::U8);
        let pointer = Ty::raw_ptr(Mutability::Mut, u8_);
        for ty in [
            pointer,
            Ty::raw_ptr(Mutability::Not, u8_),
            u8_,
            Ty::UNIT,
            Ty::raw_ptr(Mutability::Mut, Ty::STR),
            Ty::raw_ptr(Mutability::Mut, Ty::slice(u8_)),
            Ty::raw_ptr(
                Mutability::Mut,
                Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)),
            ),
        ] {
            let supported =
                matches!(ty.kind(), TyKind::RawPtr(Mutability::Mut, t) if !t.is_unsized());
            for op in ["load", "store", "cas", "add", "sub", "fence"] {
                let address = Ty::raw_ptr(
                    if op == "load" {
                        Mutability::Not
                    } else {
                        Mutability::Mut
                    },
                    ty,
                );
                let sig = flux_ty::FnSig {
                    params: if op == "load" {
                        vec![address]
                    } else if op == "cas" {
                        vec![address, ty, ty]
                    } else {
                        vec![address, ty]
                    }
                    .into(),
                    ret: if op == "store" { Ty::UNIT } else { ty },
                };
                let valid = supported && matches!(op, "load" | "store" | "cas");
                assert_eq!(
                    valid_atomic_signature(op, AtomicWord::Ptr, &[ty], &sig),
                    valid
                );
                if valid {
                    let mut bad = sig.clone();
                    bad.ret = Ty::BOOL;
                    assert!(!valid_atomic_signature(op, AtomicWord::Ptr, &[ty], &bad));
                    let mut bad = sig.clone();
                    let mut params = bad.params.to_vec();
                    params[0] = pointer;
                    bad.params = params.into();
                    assert!(!valid_atomic_signature(op, AtomicWord::Ptr, &[ty], &bad));
                    assert!(!valid_atomic_signature(op, AtomicWord::Ptr, &[u8_], &sig));
                    assert!(!valid_atomic_signature(op, AtomicWord::Ptr, &[], &sig));
                }
            }
        }
        for name in [
            "__atomic_ptr_load_release",
            "__atomic_ptr_load_acqrel",
            "__atomic_ptr_store_acquire",
            "__atomic_ptr_store_acqrel",
            "__atomic_ptr_cas_release_relaxed",
            "__atomic_ptr_fence_acquire",
            "__atomic_ptr_store_unknown",
        ] {
            assert!(atomic_intrinsic(name).is_none(), "{name}");
        }
    }

    #[test]
    fn atomic_bridge_rejects_substitutions_and_invalid_intrinsic_orders() {
        for width in [
            flux_ty::IntTy::Usize,
            flux_ty::IntTy::U8,
            flux_ty::IntTy::U16,
            flux_ty::IntTy::U32,
        ] {
            let bridge = match width {
                flux_ty::IntTy::U8 => AtomicWord::U8,
                flux_ty::IntTy::U16 => AtomicWord::U16,
                flux_ty::IntTy::U32 => AtomicWord::U32,
                _ => AtomicWord::Usize,
            };
            let word = Ty::int(width);
            for ty in [
                word,
                Ty::int(flux_ty::IntTy::Usize),
                Ty::int(flux_ty::IntTy::U8),
                Ty::int(flux_ty::IntTy::I32),
                Ty::int(flux_ty::IntTy::U64),
                Ty::int(flux_ty::IntTy::U32),
                Ty::BOOL,
                Ty::UNIT,
                Ty::raw_ptr(Mutability::Mut, word),
            ] {
                for op in ["load", "store", "add", "sub", "cas"] {
                    let ptr = Ty::raw_ptr(
                        if op == "load" {
                            Mutability::Not
                        } else {
                            Mutability::Mut
                        },
                        ty,
                    );
                    let params = match op {
                        "load" => vec![ptr],
                        "cas" => vec![ptr, ty, ty],
                        _ => vec![ptr, ty],
                    };
                    let sig = flux_ty::FnSig {
                        params: params.into(),
                        ret: if op == "store" { Ty::UNIT } else { ty },
                    };
                    let supported = width == flux_ty::IntTy::Usize
                        || matches!(op, "load" | "store" | "cas")
                        || width == flux_ty::IntTy::U32 && op == "add";
                    assert_eq!(
                        valid_atomic_signature(op, bridge, &[ty], &sig),
                        ty == word && supported
                    );
                    if ty == word && supported {
                        let mut bad = sig.clone();
                        bad.ret = Ty::BOOL;
                        assert!(!valid_atomic_signature(op, bridge, &[ty], &bad));
                        let mut bad = sig.clone();
                        let mut params = bad.params.to_vec();
                        params[0] = Ty::raw_ptr(
                            if op == "load" {
                                Mutability::Mut
                            } else {
                                Mutability::Not
                            },
                            word,
                        );
                        bad.params = params.into();
                        assert!(!valid_atomic_signature(op, bridge, &[ty], &bad));
                    }
                    assert!(!valid_atomic_signature(op, bridge, &[], &sig));
                }
            }
        }
        for name in [
            "__atomic_usize_load_release",
            "__atomic_usize_load_acqrel",
            "__atomic_usize_store_acquire",
            "__atomic_usize_store_acqrel",
            "__atomic_usize_fence_relaxed",
            "__atomic_usize_cas_unknown",
            "__atomic_u32_load_release",
            "__atomic_u32_load_acqrel",
            "__atomic_u32_store_acquire",
            "__atomic_u32_store_acqrel",
            "__atomic_u32_add_unknown",
            "__atomic_u64_add_relaxed",
            "__atomic_ptr_add_relaxed",
            "__atomic_u32_sub_relaxed",
            "__atomic_u32_cas_unknown",
            "__atomic_u32_fence_acquire",
        ] {
            assert!(atomic_intrinsic(name).is_none(), "{name}");
        }
        let word = Ty::int(flux_ty::IntTy::Usize);
        let bad = flux_ty::FnSig {
            params: vec![Ty::raw_ptr(Mutability::Mut, word), word].into(),
            ret: Ty::BOOL,
        };
        assert!(!valid_atomic_signature(
            "add",
            AtomicWord::Usize,
            &[word],
            &bad
        ));
    }
}
