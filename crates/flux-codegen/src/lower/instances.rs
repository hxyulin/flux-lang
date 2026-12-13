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
///
/// With `reuse`, each instance starts from empty tables, so what it made can
/// be kept on its own, and an unchanged instance copies what it made before.
pub(super) fn lower<'a>(
    ctx: &mut Ctx<'a>,
    inputs: Inputs<'a>,
    naming: Naming<'a>,
    instances: &[Instance],
    workers: usize,
    mut timings: Option<&mut LoweringTimings>,
    reuse: Option<reuse::Session<'_>>,
) -> Vec<Function> {
    let next = AtomicUsize::new(0);
    let workers = workers.min(instances.len().div_ceil(CHUNK));
    let session = reuse.as_ref();
    // A whole program's statics are pending from the start. They belong to
    // no instance, so keep them out of the first one's tables.
    let statics = session.map(|_| std::mem::take(&mut ctx.pending_statics));
    let (mut chunks, kept) = std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        let next = &next;
        for _ in 1..workers {
            let definitions = ctx.symbols.definitions.borrow().fork();
            let helper = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    help(inputs, naming, definitions, instances, next, session)
                });
            // The calling worker can finish all remaining instances.
            let Ok(helper) = helper else { break };
            helpers.push(helper);
        }
        let (mut chunks, mut kept) = drain(ctx, instances, next, timings.as_deref_mut(), session);
        for helper in helpers {
            let (lowered, part, helper_kept) = helper.join().expect("lowering worker panicked");
            chunks.extend(lowered);
            kept.extend(helper_kept);
            part.merge(ctx);
        }
        (chunks, kept)
    });
    if let Some(mut statics) = statics {
        statics.append(&mut ctx.pending_statics);
        ctx.pending_statics = statics;
    }
    if let Some(session) = reuse {
        if let Some(timings) = timings {
            timings.reused = Some((session.reused(), instances.len()));
        }
        // An evaluation failure is reported only by the first instance that
        // needs the constant, so the others' entries would hide it.
        if ctx.evaluator.failures.is_empty() && ctx.data_errors.is_empty() {
            session.finish(kept);
        }
    }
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
    reuse: Option<&reuse::Session<'_>>,
) -> (Vec<Chunk>, Vec<reuse::Kept>) {
    let mut chunks = Vec::new();
    let mut kept = Vec::new();
    // What this worker's instances made, while `ctx` holds one instance's.
    let mut made = reuse.map(|_| Part::take(ctx));
    loop {
        let start = next.fetch_add(CHUNK, Ordering::Relaxed);
        if start >= instances.len() {
            if let Some(made) = made {
                made.merge(ctx);
            }
            return (chunks, kept);
        }
        let end = (start + CHUNK).min(instances.len());
        let mut functions = Vec::new();
        for &instance in &instances[start..end] {
            match (reuse, &mut made) {
                (Some(session), Some(made)) => reuse_or_lower(
                    ctx,
                    session,
                    instance,
                    &mut functions,
                    made,
                    &mut kept,
                    timings.as_deref_mut(),
                ),
                _ => lower_instance(ctx, instance, &mut functions, timings.as_deref_mut()),
            }
        }
        chunks.push((start, functions));
    }
}

/// Copies what `instance` made in the last build if its body is unchanged,
/// and otherwise lowers it from empty tables and keeps what it makes.
fn reuse_or_lower(
    ctx: &mut Ctx<'_>,
    session: &reuse::Session<'_>,
    instance: Instance,
    functions: &mut Vec<Function>,
    made: &mut Part,
    kept: &mut Vec<reuse::Kept>,
    timings: Option<&mut LoweringTimings>,
) {
    let symbol = instance_symbol(ctx.hir, ctx.symbols, instance);
    let body = session.body(instance.function);
    if let Some(entry) = body.and_then(|body| session.reusable(&symbol, body)) {
        functions.extend(entry.functions.iter().cloned());
        made.generated_functions
            .extend(entry.generated.iter().cloned());
        made.data.extend(entry.data.iter().cloned());
        made.uses_abort |= entry.uses_abort;
        kept.push((symbol, std::sync::Arc::clone(entry)));
        return;
    }
    ctx.forget_instance_tables();
    let first = functions.len();
    lower_instance(ctx, instance, functions, timings);
    let part = Part::take(ctx);
    if let Some(body) = body
        && part.is_reusable()
    {
        let entry = reuse::Entry::new(
            body,
            functions[first..].to_vec(),
            part.generated_functions.clone(),
            part.data.clone(),
            part.uses_abort,
        );
        kept.push((symbol, std::sync::Arc::new(entry)));
    }
    made.append(part);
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
    if cfg!(debug_assertions) {
        flux_mir::validate::assert_valid(
            items,
            sigs,
            &[],
            &body,
            &items.functions[instance.function].name,
        );
    }
    if let (Some(timings), Some((substitute, start))) = (timings, substituted) {
        timings.substitute += substitute;
        timings.validate += start.elapsed();
    }
    // A program holds every lowered function until its units compile, and
    // the builder's arenas grow by doubling: trim what they did not fill.
    let mut function = ctx.function(instance, &body, false);
    function.shrink_to_fit();
    functions.push(function);
    if ctx.has_pointer_wrapper(instance) {
        let mut function = ctx.function(instance, &body, true);
        function.shrink_to_fit();
        functions.push(function);
    }
}

fn help<'a>(
    inputs: Inputs<'a>,
    naming: Naming<'a>,
    definitions: DefinitionKeys<'a>,
    instances: &[Instance],
    next: &AtomicUsize,
    reuse: Option<&reuse::Session<'_>>,
) -> (Vec<Chunk>, Part, Vec<reuse::Kept>) {
    let (items, sigs) = (&inputs.hir.items, &inputs.typed.sigs);
    let _shapes = shapes::scope(sigs);
    let _queries = flux_solve::remember_solver_queries(items, sigs);
    let _fields = flux_solve::remember_field_types(sigs);
    let _headers = flux_solve::remember_impl_headers(items, sigs);
    let symbols = Symbols::new(naming, definitions);
    let names = |id: flux_hir::ConstId| items.const_name(id);
    let mut ctx = Ctx::new(inputs, &symbols, &names);
    let (chunks, kept) = drain(&mut ctx, instances, next, None, reuse);
    let mut part = Part::take(&mut ctx);
    if ctx
        .compilation
        .is_some_and(|c| matches!(c.kind, OutputKind::Library(_)))
    {
        part.location_ends = library_ir::take_location_ends(&mut ctx);
    }
    part.named = symbols.instances.take();
    (chunks, part, kept)
}

/// What a helper's instances add to the module besides their functions.
struct Part {
    named: FxHashMap<Instance, String>,
    location_ends: FxHashMap<flux_hir::FileId, u32>,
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
    /// Moves out what `ctx` made, leaving it as a new worker's.
    fn take(ctx: &mut Ctx<'_>) -> Part {
        Part {
            named: FxHashMap::default(),
            location_ends: FxHashMap::default(),
            call_hints: std::mem::take(&mut ctx.call_hints),
            inline_refs: ctx.inline_refs.as_mut().map(std::mem::take),
            push_layouts: std::mem::take(&mut ctx.push_layouts),
            generated_functions: std::mem::take(&mut ctx.generated_functions),
            pending_statics: std::mem::take(&mut ctx.pending_statics),
            failures: std::mem::take(&mut ctx.evaluator.failures),
            uses_abort: std::mem::replace(&mut ctx.uses_abort, false),
            data: std::mem::take(&mut ctx.data),
            data_errors: std::mem::take(&mut ctx.data_errors),
        }
    }

    /// Whether a later build can copy this instance's part. A whole program
    /// emits every static, so its pending statics need not be kept.
    fn is_reusable(&self) -> bool {
        self.call_hints.last.is_empty()
            && self.call_hints.unwrap.is_empty()
            && self.inline_refs.as_ref().is_none_or(FxHashMap::is_empty)
            && self.push_layouts.is_empty()
            && self.failures.is_empty()
            && self.data_errors.is_empty()
    }

    fn append(&mut self, other: Part) {
        self.named.extend(other.named);
        self.call_hints.last.extend(other.call_hints.last);
        self.call_hints.unwrap.extend(other.call_hints.unwrap);
        if let (Some(refs), Some(other)) = (&mut self.inline_refs, other.inline_refs) {
            refs.extend(other);
        }
        self.push_layouts.extend(other.push_layouts);
        self.generated_functions.extend(other.generated_functions);
        self.pending_statics.extend(other.pending_statics);
        self.failures.extend(other.failures);
        self.uses_abort |= other.uses_abort;
        self.data.extend(other.data);
        self.data_errors.extend(other.data_errors);
    }

    fn merge(self, ctx: &mut Ctx<'_>) {
        ctx.symbols.instances.borrow_mut().extend(self.named);
        library_ir::include_locations(&mut ctx.location_ends, self.location_ends);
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
