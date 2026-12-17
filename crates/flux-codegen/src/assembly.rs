//! keel's stack slot passes, in functions with assembly in them.
//!
//! keel leaves every slot of such a function in memory: in C, assembly may look
//! at the frame. In Rust it reaches only what its operands lead to, which is
//! what a call reaches. These passes see it as one.

use keel_ir::{AbiParam, CallConv, Function, Inst, InstData, Signature};
use keel_opt::{OptimizationContext, Pass};

/// The keel pass of this name, run as if assembly was a call.
pub(crate) struct BesideAssembly(pub(crate) &'static str);

impl BesideAssembly {
    fn pass(&self) -> &'static dyn Pass {
        keel_opt::find_pass(self.0).expect("one of keel's passes")
    }
}

impl Pass for BesideAssembly {
    fn name(&self) -> &'static str {
        self.0
    }

    fn description(&self) -> &'static str {
        self.pass().description()
    }

    fn run(&self, f: &mut Function, context: &OptimizationContext) -> bool {
        let pass = self.pass();
        let has_assembly = (f.layout_insts())
            .any(|(_, inst)| matches!(f.inst_data(inst), InstData::InlineAsm { .. }));
        if !has_assembly {
            return pass.run(f, context);
        }
        let before = f.clone();
        let hidden = Hidden::hide(f);
        // Hiding adds callees, so a pass that changes nothing gets the
        // function back as it was.
        if !pass.run(f, context) {
            *f = before;
            return false;
        }
        hidden.restore(f);
        true
    }

    fn deterministic(&self) -> bool {
        self.pass().deterministic()
    }

    fn parallel_function_pass(&self) -> bool {
        self.pass().parallel_function_pass()
    }

    fn requires_canonical_form(&self) -> bool {
        self.pass().requires_canonical_form()
    }
}

/// The assembly that calls stand for.
struct Hidden {
    assembly: Vec<(Inst, InstData)>,
}

impl Hidden {
    fn hide(f: &mut Function) -> Self {
        let is_assembly =
            |&(_, inst): &(_, Inst)| matches!(f.inst_data(inst), InstData::InlineAsm { .. });
        let found: Vec<Inst> = (f.layout_insts().filter(is_assembly))
            .map(|(_, inst)| inst)
            .collect();
        let assembly = (found.into_iter().enumerate())
            .map(|(i, inst)| {
                let args = match f.inst_data(inst) {
                    InstData::InlineAsm { args, .. } => args.clone(),
                    _ => unreachable!("assembly"),
                };
                let types = |values: &[_]| {
                    (values.iter().map(|&v| AbiParam::new(f.value_type(v)))).collect()
                };
                let signature = Signature {
                    params: types(&args),
                    returns: types(f.inst_results(inst)),
                    cc: CallConv::Fast,
                    x86_vector_abi: None,
                    variadic: false,
                    returns_twice: false,
                };
                // A callee of its own for each signature. Code generation
                // checks every signature a function has, but only the
                // callees that it calls.
                let func = f.import_function(&format!("__flux_assembly.{i}"), signature);
                let call = InstData::Call {
                    func,
                    args: args.into(),
                };
                let assembly = std::mem::replace(f.inst_data_mut(inst), call);
                (inst, assembly)
            })
            .collect();
        Hidden { assembly }
    }

    /// Puts the assembly back, with the operands the calls have by now.
    fn restore(self, f: &mut Function) {
        for (inst, mut assembly) in self.assembly {
            if let (InstData::Call { args: now, .. }, InstData::InlineAsm { args, .. }) =
                (f.inst_data_mut(inst), &mut assembly)
            {
                *args = now.to_vec();
            }
            *f.inst_data_mut(inst) = assembly;
        }
        f.compact_callees();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "func @f(i64, i64) -> i64 {
    ss0 = stack_slot 8, align 8
block0(v0: i64, v1: i64):
    v2 = stack_addr ss0
    store align 8 v0, v2
    v3 = asm \"eor %0, %1, %2\", \"=r,r,r\"(v0, v1) -> i64
    v4 = load.i64 align 8 v2
    v5 = iadd v3, v4
    return v5
}
";

    /// The assembly reaches only its operands, so the slot's value is known
    /// after it.
    #[test]
    fn a_slot_that_assembly_cannot_reach_is_forwarded() {
        let mut module = keel_ir::parse(TEXT).unwrap();
        let f = &mut module.functions[0];
        let context = OptimizationContext::default();
        BesideAssembly("stack-forward").run(f, &context);
        let text = f.to_string();
        assert!(!text.contains("load.i64"), "{text}");
        assert!(text.contains("asm \"eor"), "{text}");
        assert!(!text.contains("call"), "{text}");
        keel_ir::verify_module(&module).unwrap();
        // keel's own pass keeps the slot in memory.
        let mut module = keel_ir::parse(TEXT).unwrap();
        keel_opt::run_passes(&mut module, &["stack-forward"]).unwrap();
        assert!(module.functions[0].to_string().contains("load.i64"));
    }
}
