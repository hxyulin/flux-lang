//! What code reachable from a set of functions can ask of the world outside
//! the program: the foreign functions and statics it names, and whether any
//! of it is assembly, which this analysis cannot read.

use std::borrow::Cow;
use std::collections::BTreeSet;

use flux_hir::{Diagnostic, Hir};
use flux_intern::Symbol;
use flux_ty::{Instance, Signatures, Ty};

use crate::{Constant, FileMir, Operand, Rvalue, StatementKind, TerminatorKind};

/// The foreign symbols a set of instances can reach.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ForeignUses {
    /// Functions declared in `extern` blocks that reachable code calls or
    /// takes the address of, by link name.
    pub functions: BTreeSet<String>,
    /// Statics declared in `extern` blocks that reachable code names.
    pub statics: BTreeSet<String>,
    /// Reachable code contains assembly, or a call this analysis cannot
    /// follow, so the two sets are incomplete.
    pub opaque: bool,
}

/// The foreign symbols code reachable from `roots` can use, when a call of a
/// function that never returns ends the run.
///
/// A function whose return type is `!` is not followed: under
/// `panic = "abort"` nothing runs in the caller after it, so what it does
/// cannot affect a result the caller returns. The caller must only use this
/// for programs built with that strategy and without threads of their own
/// (`pthread_create` appears in [`ForeignUses::functions`] when one is
/// reachable).
///
/// The instances of the functions in `accounted` are not followed either:
/// the caller answers for what they do.
pub fn reachable(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    roots: &[Instance],
    accounted: &[flux_hir::FunctionId],
    workers: usize,
) -> Result<ForeignUses, Diagnostic> {
    let items = &hir.items;
    let diverges = |instance: Instance| {
        sigs[instance.function].ret == Ty::NEVER || accounted.contains(&instance.function)
    };
    let collected = crate::mono::collect_linked_roots_with_workers(
        hir,
        sigs,
        mir,
        roots,
        Some(&diverges),
        workers,
    )?;
    let mut uses = ForeignUses::default();
    let symbol = |name: Symbol| name.as_str().to_owned();
    let function = |uses: &mut ForeignUses, id: flux_hir::FunctionId| {
        let data = &items.functions[id];
        if data.is_extern {
            uses.functions
                .insert(symbol(data.link_name.unwrap_or(data.name)));
        }
    };
    for &instance in &collected.reified {
        function(&mut uses, instance.function);
    }
    let mut read = rustc_hash::FxHashSet::default();
    for &instance in &collected.instances {
        if diverges(instance) {
            continue;
        }
        if items.functions[instance.function].is_naked {
            uses.opaque = true;
            continue;
        }
        // A foreign function is named where it is called, whatever the
        // caller's generic arguments, so one read of a body serves all of
        // its instances. Only a compiler-made body needs its instance.
        let _ = mir.function_body(items, sigs, instance.function);
        let body = if let Some(generated) = crate::coroutine::body_of(hir, sigs, mir, instance) {
            Cow::Owned(generated)
        } else if let Some((body, _)) = mir.instance_body(items, instance) {
            if !read.insert(std::ptr::from_ref(body)) {
                continue;
            }
            Cow::Borrowed(body)
        } else {
            crate::mono::body_of(hir, sigs, mir, instance)
        };
        for block in body.blocks.values() {
            let operand = |uses: &mut ForeignUses, operand: &Operand| match operand {
                Operand::Const(Constant::Fn { function: id, .. }) => function(uses, *id),
                Operand::Const(Constant::Static { id, .. }) => {
                    if let Some(symbol) = items.consts[*id].extern_symbol {
                        uses.statics.insert(symbol.as_str().to_owned());
                    }
                }
                _ => {}
            };
            for statement in &block.statements {
                let StatementKind::Assign(_, rvalue) = &statement.kind else {
                    continue;
                };
                if matches!(rvalue, Rvalue::InlineAsm { .. }) {
                    uses.opaque = true;
                }
                for op in rvalue.operands() {
                    operand(&mut uses, op);
                }
            }
            for op in block.terminator.kind.operands() {
                operand(&mut uses, op);
            }
            if let TerminatorKind::Call { func, .. } = &block.terminator.kind {
                let data = &items.functions[*func];
                if data.is_extern {
                    uses.functions
                        .insert(symbol(data.link_name.unwrap_or(data.name)));
                }
            }
        }
    }
    Ok(uses)
}
