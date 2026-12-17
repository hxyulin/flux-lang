//! Locals that never get a value.
//!
//! `let buffer = [MaybeUninit::<u8>::uninit(); 40];` names 40 bytes and gives
//! them no value. Taken literally it copies one unwritten byte 40 times, then
//! copies the array into `buffer`: formatting a number with `itoa` or `zmij`
//! spent more time there than on the digits. Reading bytes that no one wrote
//! gives no value either, so storing what was read can be left out, and so can
//! whatever is built only from such reads.

use flux_mir::{AggregateKind, Operand, Rvalue, StatementKind, TerminatorKind};
use flux_ty::{Ty, TyKind};

use super::{Lower, is_memory};

impl Lower<'_, '_, '_> {
    /// Marks the locals in memory that no assignment gives a value. A local
    /// whose address is taken may get one through the address.
    pub(super) fn find_uninit_locals(&mut self, borrowed: &[bool]) {
        let body = self.body;
        // Every other local is given a value before it is read.
        if !body
            .locals
            .iter()
            .any(|(_, decl)| self.is_maybe_uninit(decl.ty))
        {
            return;
        }
        self.uninit = body
            .locals
            .iter()
            .map(|(local, decl)| !borrowed[local.index()] && is_memory(self.sigs, decl.ty))
            .collect();
        for param in body.params() {
            self.uninit[param.index()] = false;
        }
        // A local built from another one loses its mark after the other does.
        let mut changed = true;
        while changed {
            changed = false;
            for block in body.blocks.values() {
                for statement in &block.statements {
                    if let StatementKind::Assign(dest, value) = &statement.kind
                        && self.uninit[dest.local.index()]
                        && !self.is_uninit(value)
                    {
                        self.uninit[dest.local.index()] = false;
                        changed = true;
                    }
                }
                let dest = match &block.terminator.kind {
                    TerminatorKind::Call { func, dest, .. } if !self.makes_uninit(*func) => dest,
                    TerminatorKind::CallIndirect { dest, .. } => dest,
                    _ => continue,
                };
                changed |= std::mem::take(&mut self.uninit[dest.local.index()]);
            }
        }
    }

    /// Whether `value` has no initialized byte, so that nothing need be stored.
    pub(super) fn is_uninit(&mut self, value: &Rvalue) -> bool {
        match value {
            Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => self.is_uninit_operand(operand),
            // An enum has a tag, and an aggregate without fields no bytes.
            Rvalue::Aggregate(AggregateKind::Variant(..), _) => false,
            Rvalue::Aggregate(_, operands) => {
                !operands.is_empty() && operands.iter().all(|op| self.is_uninit_operand(op))
            }
            _ => false,
        }
    }

    fn is_uninit_operand(&mut self, operand: &Operand) -> bool {
        use flux_mir::{Constant, eval::Value};
        match *operand {
            Operand::Copy(ref place) | Operand::Move(ref place) => {
                self.uninit.get(place.local.index()) == Some(&true) && !place.has_deref()
            }
            Operand::Const(Constant::Item { id, args, ty }) if self.is_maybe_uninit(ty) => {
                matches!(
                    self.ctx.constant_item_value(id, args),
                    Some(Value::Uninit(_))
                )
            }
            Operand::Const(Constant::Inline { index, ty }) if self.is_maybe_uninit(ty) => {
                let constant = &self.body.inline_constants[index as usize];
                let value =
                    self.ctx
                        .evaluator
                        .eval_inline_constant(constant, &[], Default::default());
                matches!(value, Ok(Value::Uninit(_)))
            }
            Operand::Const(_) => false,
        }
    }

    /// Whether `function` is `MaybeUninit::uninit`, whose result has no value.
    pub(super) fn makes_uninit(&self, function: flux_hir::FunctionId) -> bool {
        let items = &self.ctx.hir.items;
        let data = &items.functions[function];
        data.params.is_empty()
            && data.intrinsic.is_none()
            && self.is_maybe_uninit(self.sigs.fns[function].ret)
            && data.name.as_str() == "uninit"
            && items.is_core(data.loc.module)
    }

    fn is_maybe_uninit(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _)
            if self.sigs.builtins.maybe_uninit == Some(adt.strukt))
    }
}
