//! Lowers the instances of a module on the workers of its compile job.
//!
//! Each worker has a [`Ctx`] of its own. What lowering an instance makes does
//! not depend on the instances before it, and everything it adds to the module
//! is named by its contents, so merging the workers' results gives the module
//! that one worker would have made.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// How many instances a worker takes at a time.
const CHUNK: usize = 32;

/// Lowers `instances` in order. `ctx` then knows everything they refer to.
pub(super) fn lower<'a>(
    ctx: &mut Ctx<'a>,
    inputs: Inputs<'a>,
    naming: Naming<'a>,
    instances: &[Instance],
    workers: usize,
    timings: Option<&mut LoweringTimings>,
) -> Vec<Function> {
    let next = AtomicUsize::new(0);
    let workers = workers.min(instances.len().div_ceil(CHUNK));
    let mut chunks = std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        for _ in 1..workers {
            let helper = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, || help(inputs, naming, instances, &next));
            // The calling worker can finish all remaining instances.
            let Ok(helper) = helper else { break };
            helpers.push(helper);
        }
        let mut chunks = drain(ctx, instances, &next, timings);
        for helper in helpers {
            let (lowered, part) = helper.join().expect("lowering worker panicked");
            chunks.extend(lowered);
            part.merge(ctx);
        }
        chunks
    });
    chunks.sort_unstable_by_key(|&(start, _)| start);
    chunks
        .into_iter()
        .flat_map(|(_, functions)| functions)
        .collect()
}

type Chunk = (usize, Vec<Function>);

fn drain(
    ctx: &mut Ctx<'_>,
    instances: &[Instance],
    next: &AtomicUsize,
    mut timings: Option<&mut LoweringTimings>,
) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    loop {
        let start = next.fetch_add(CHUNK, Ordering::Relaxed);
        if start >= instances.len() {
            return chunks;
        }
        let end = (start + CHUNK).min(instances.len());
        let mut functions = Vec::new();
        for &instance in &instances[start..end] {
            lower_instance(ctx, instance, &mut functions, timings.as_deref_mut());
        }
        chunks.push((start, functions));
    }
}

fn lower_instance(
    ctx: &mut Ctx<'_>,
    instance: Instance,
    functions: &mut Vec<Function>,
    timings: Option<&mut LoweringTimings>,
) {
    let items = &ctx.hir.items;
    let sigs = &ctx.typed.sigs;
    let start = timings.is_some().then(std::time::Instant::now);
    let body = flux_mir::mono::body_of(ctx.hir, sigs, ctx.mir, instance);
    let substituted = start.map(|start| (start.elapsed(), std::time::Instant::now()));
    flux_mir::validate::assert_valid(
        items,
        sigs,
        &[],
        &body,
        &items.functions[instance.function].name,
    );
    if let (Some(timings), Some((substitute, start))) = (timings, substituted) {
        timings.substitute += substitute;
        timings.validate += start.elapsed();
    }
    functions.push(ctx.function(instance, &body, false));
    if ctx.has_pointer_wrapper(instance) {
        functions.push(ctx.function(instance, &body, true));
    }
}

fn help(
    inputs: Inputs<'_>,
    naming: Naming<'_>,
    instances: &[Instance],
    next: &AtomicUsize,
) -> (Vec<Chunk>, Part) {
    let (items, sigs) = (&inputs.hir.items, &inputs.typed.sigs);
    let _shapes = shapes::scope(sigs);
    let _queries = flux_solve::remember_solver_queries(items, sigs);
    let _fields = flux_solve::remember_field_types(sigs);
    let _headers = flux_solve::remember_impl_headers(items, sigs);
    let symbols = Symbols::new(naming);
    let names = |id: flux_hir::ConstId| items.const_name(id);
    let mut ctx = Ctx::new(inputs, &symbols, &names);
    let chunks = drain(&mut ctx, instances, next, None);
    let part = Part {
        named: symbols.instances.take(),
        call_hints: ctx.call_hints,
        inline_refs: ctx.inline_refs,
        push_layouts: ctx.push_layouts,
        generated_functions: ctx.generated_functions,
        pending_statics: ctx.pending_statics,
        failures: ctx.evaluator.failures,
        uses_abort: ctx.uses_abort,
        data: ctx.data,
        data_errors: ctx.data_errors,
    };
    (chunks, part)
}

/// What a helper's instances add to the module besides their functions.
struct Part {
    named: FxHashMap<Instance, String>,
    call_hints: crate::slice_last::CallHints,
    inline_refs: Option<FxHashMap<String, Instance>>,
    push_layouts: FxHashMap<String, push_slots::VecLayout>,
    generated_functions: Vec<Function>,
    pending_statics: Vec<flux_hir::ConstId>,
    failures: Vec<(flux_ty::ConstInstance, flux_mir::eval::EvalError)>,
    uses_abort: bool,
    data: Vec<DataObject>,
    data_errors: Vec<Diagnostic>,
}

impl Part {
    fn merge(self, ctx: &mut Ctx<'_>) {
        ctx.symbols.instances.borrow_mut().extend(self.named);
        ctx.call_hints.last.extend(self.call_hints.last);
        ctx.call_hints.unwrap.extend(self.call_hints.unwrap);
        if let (Some(refs), Some(part)) = (&mut ctx.inline_refs, self.inline_refs) {
            refs.extend(part);
        }
        ctx.push_layouts.extend(self.push_layouts);
        ctx.generated_functions.extend(self.generated_functions);
        ctx.retained_statics.extend(&self.pending_statics);
        ctx.pending_statics.extend(self.pending_statics);
        ctx.evaluator.failures.extend(self.failures);
        ctx.uses_abort |= self.uses_abort;
        ctx.data.extend(self.data);
        ctx.data_errors.extend(self.data_errors);
    }
}
