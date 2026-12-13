//! C entry point (`main`) lowering for executable outputs.

use super::*;

pub(super) fn build_entry_point(
    ctx: &mut Ctx<'_>,
    symbols: &Symbols<'_>,
    compilation: Option<Compilation<'_>>,
) -> Option<(Function, FunctionId)> {
    let hir = ctx.hir;
    let typed = ctx.typed;
    let mir = ctx.mir;
    let items = &hir.items;
    let root = items.module_of(items.main_crate());
    let (id, _) = items
        .functions
        .iter()
        .find(|(id, f)| {
            !items.uses_native_entry(items.main_crate())
                && f.name.as_str() == items.entry_function_name(items.main_crate())
                && f.loc.module == root
                && !f.is_extern
                && f.owner.is_none()
                && mir.bodies.get(*id).is_some()
        })
        .filter(|_| compilation.is_none_or(|c| matches!(c.kind, OutputKind::Executable)))?;
    let instance = Instance {
        function: id,
        args: &[],
    };
    let sig = &flux_solve::traits::instance_sig(items, &typed.sigs, id, &[]);
    let flush = items
        .lang_fns
        .get(&flux_intern::Symbol::intern("flush_stdout"))
        .filter(|&&f| mir.has_function_body(f))
        .map(|&f| {
            let instance = Instance {
                function: f,
                args: &[],
            };
            let flush_sig = ctx.instance_signature(instance, &typed.sigs[f], false);
            (instance_symbol(hir, symbols, instance), flush_sig)
        });
    let init = items
        .lang_fns
        .get(&flux_intern::Symbol::intern("args_init"))
        .filter(|&&f| mir.has_function_body(f))
        .map(|&f| {
            let instance = Instance {
                function: f,
                args: &[],
            };
            let init_sig = ctx.instance_signature(instance, &typed.sigs[f], false);
            (instance_symbol(hir, symbols, instance), init_sig)
        });
    let runner = if sig.ret != Ty::UNIT && sig.ret != Ty::NEVER {
        flux_ty::entry::main_runner(items, &typed.sigs).map(|function| {
            let instance = Instance {
                function,
                args: Ty::list(&[flux_solve::traits::reveal(&typed.sigs, sig.ret)]),
            };
            let signature =
                flux_solve::traits::instance_sig(items, &typed.sigs, function, instance.args);
            let runner_sig = ctx.instance_signature(instance, &signature, false);
            (instance_symbol(hir, symbols, instance), runner_sig)
        })
    } else {
        None
    };
    let (main_symbol, main_sig, main_location) = if runner.is_some() {
        (
            ctx.pointer_symbol(instance),
            ctx.instance_signature(instance, sig, true),
            None,
        )
    } else {
        let location = ctx.takes_location(instance).then(|| {
            let data = &items.functions[id];
            ctx.location(data.loc.file, data.def_range.start())
        });
        (
            instance_symbol(hir, symbols, instance),
            ctx.instance_signature(instance, sig, false),
            location,
        )
    };
    let entry = entry_point(
        &main_symbol,
        &main_sig,
        main_location.as_deref(),
        sig.ret == Ty::NEVER,
        flush,
        runner,
        init,
        (mir.panic_strategy == flux_mir::PanicStrategy::Unwind).then_some("__flux_panic_finish"),
    );
    Some((entry, id))
}

/// `int main(int argc, char **argv)`: calls the Rust `main`, then
/// `flush`, which writes out what stdout holds, as std's runtime does,
/// and returns 0.
#[allow(clippy::too_many_arguments)]
pub(super) fn entry_point(
    rust_main: &str,
    main_sig: &Signature,
    main_location: Option<&str>,
    never: bool,
    flush: Option<(String, Signature)>,
    runner: Option<(String, Signature)>,
    init: Option<(String, Signature)>,
    unwind_finish: Option<&str>,
) -> Function {
    let mut function = Function::new(
        "main",
        Signature::new(&[Type::I32, Type::Ptr], &[Type::I32]),
    );
    if unwind_finish.is_some() {
        function.personality = Some(unwind::PERSONALITY.into());
        function.attrs.nounwind = true;
    }
    let mut b = FunctionBuilder::new(&mut function);
    let entry = b.create_block();
    let landing = unwind_finish.map(|_| b.create_block());
    b.switch_to_block(entry);
    let argc = b.append_block_param(entry, Type::I32);
    let argv = b.append_block_param(entry, Type::Ptr);
    if let Some((name, sig)) = init {
        let init = b.import_function(&name, sig);
        unwind::entry_call(&mut b, init, &[argc, argv], landing);
    }
    let callee = b.import_function(rust_main, main_sig.clone());
    let status = if let Some((name, sig)) = runner {
        let address = b.ins().symbol_addr(keel_ir::Symbol::Func(callee));
        let runner = b.import_function(&name, sig);
        let call = unwind::entry_call(&mut b, runner, &[address], landing);
        Some(b.function().inst_results(call)[0])
    } else {
        let mut args = Values::new();
        if let Some(location) = main_location {
            let data = b.import_data(location);
            args.push(b.ins().symbol_addr(keel_ir::Symbol::Data(data)));
        }
        unwind::entry_call(&mut b, callee, &args, landing);
        None
    };
    if let Some((flush, flush_sig)) = flush.as_ref().filter(|_| !never) {
        let flush = b.import_function(flush, flush_sig.clone());
        unwind::entry_call(&mut b, flush, &[], landing);
    }
    if never {
        b.ins().trap();
    } else {
        let code = status.unwrap_or_else(|| b.ins().iconst(Type::I32, 0));
        b.ins().return_(&[code]);
    }
    if let Some((landing, finish)) = landing.zip(unwind_finish) {
        b.switch_to_block(landing);
        let pad = b.ins().build(keel_ir::InstData::LandingPad {
            clauses: vec![keel_ir::Clause::Catch(None)],
        });
        let exception = b.function().inst_results(pad)[0];
        let finish = b.import_function(finish, Signature::new(&[Type::Ptr], &[Type::I32]));
        let status = b.ins().call(finish, &[exception]);
        let status = b.function().inst_results(status)[0];
        if let Some((name, sig)) = flush {
            let flush = b.import_function(&name, sig);
            b.ins().call(flush, &[]);
        }
        b.ins().return_(&[status]);
    }
    b.seal_all_blocks();
    b.finalize();
    function
}
