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

/// How much work each thread on a borrowed slot must find.
const CHUNKS_PER_HELPER: usize = 4;

/// What became of one instance of a program that records summaries.
pub(super) struct Record {
    pub(super) name: reuse::InstanceName,
    /// The identity of its body, if a later build may skip it.
    pub(super) body: Option<[u8; 32]>,
    /// The last build's instance, when this build did not lower it.
    pub(super) reused: Option<u32>,
    /// How many functions it has in the module: two with a pointer wrapper.
    pub(super) functions: u8,
}

/// Lowers `instances` in order. `ctx` then knows everything they refer to.
///
/// With `borrow`, it also uses the job slots that the crate graph leaves idle,
/// as soon as there are any.
///
/// With `reuse`, an instance that the last build lowered from the same
/// inputs gets a function without a body for each of its entries in that
/// build's table, and the result has a [`Record`] for every instance. `reuse`
/// also has the node of each instance in the program's graph, or no nodes.
#[allow(clippy::too_many_arguments)]
pub(super) fn lower<'a>(
    ctx: &mut Ctx<'a>,
    inputs: Inputs<'a>,
    naming: Naming<'a>,
    instances: &[Instance],
    workers: usize,
    borrow: bool,
    mut timings: Option<&mut LoweringTimings>,
    reuse: Option<(&reuse::Session<'_>, &[u32])>,
) -> (Vec<Function>, Vec<Record>) {
    let next = AtomicUsize::new(0);
    let workers = workers.min(instances.len().div_ceil(CHUNK));
    let mut chunks = std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        let next = &next;
        let mut start_helpers = |ctx: &Ctx<'a>| {
            let left = (instances.len()).saturating_sub(next.load(Ordering::Relaxed));
            loop {
                let slot = if helpers.len() + 1 < workers {
                    None
                } else if borrow
                    && helpers.len() + 1 < left / (CHUNKS_PER_HELPER * CHUNK)
                    && let Some(slot) = crate::workers::borrow(std::time::Duration::ZERO)
                {
                    Some(slot)
                } else {
                    break;
                };
                let definitions = ctx.symbols.definitions.borrow().fork();
                let helper = std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        let _slot = slot;
                        help(inputs, naming, definitions, instances, next, reuse)
                    });
                // The calling worker can finish all remaining instances.
                let Ok(helper) = helper else { break };
                helpers.push(helper);
            }
        };
        start_helpers(ctx);
        let mut chunks = drain(
            ctx,
            instances,
            next,
            timings.as_deref_mut(),
            reuse,
            &mut |ctx| {
                if borrow {
                    start_helpers(ctx);
                }
            },
        );
        for helper in helpers {
            let (lowered, part) = helper.join().expect("lowering worker panicked");
            chunks.extend(lowered);
            part.merge(ctx);
        }
        chunks
    });
    if let (Some((session, _)), Some(timings)) = (reuse, timings) {
        timings.reused = Some((session.reused(), instances.len()));
    }
    chunks.sort_unstable_by_key(|chunk| chunk.start);
    let total = chunks.iter().map(|chunk| chunk.functions.len()).sum();
    let mut functions = Vec::with_capacity(total);
    let mut records = Vec::with_capacity(instances.len());
    for mut chunk in chunks {
        functions.append(&mut chunk.functions);
        records.append(&mut chunk.records);
    }
    (functions, records)
}

struct Chunk {
    start: usize,
    functions: Vec<Function>,
    records: Vec<Record>,
}

fn drain<'a>(
    ctx: &mut Ctx<'a>,
    instances: &[Instance],
    next: &AtomicUsize,
    mut timings: Option<&mut LoweringTimings>,
    reuse: Option<(&reuse::Session<'_>, &[u32])>,
    before: &mut dyn FnMut(&Ctx<'a>),
) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    loop {
        before(ctx);
        let start = next.fetch_add(CHUNK, Ordering::Relaxed);
        if start >= instances.len() {
            return chunks;
        }
        let end = (start + CHUNK).min(instances.len());
        let mut functions = Vec::new();
        let mut records = Vec::new();
        for (index, &instance) in (start..end).zip(&instances[start..end]) {
            match reuse {
                Some((session, nodes)) => records.push(reuse_or_lower(
                    ctx,
                    session,
                    instance,
                    nodes.get(index).copied(),
                    &mut functions,
                    timings.as_deref_mut(),
                )),
                None => lower_instance(ctx, instance, &mut functions, timings.as_deref_mut()),
            }
        }
        chunks.push(Chunk {
            start,
            functions,
            records,
        });
    }
}

/// A function that stands for one the last build lowered: the module has
/// its name, and its entry in that build's table has the rest.
pub(super) fn summarized(name: &str) -> Function {
    Function::new(name, Signature::new(&[], &[]))
}

/// Lowers `instance`, unless the last build lowered it from the same body:
/// then its functions keep their entries in that build's table.
fn reuse_or_lower(
    ctx: &mut Ctx<'_>,
    session: &reuse::Session<'_>,
    instance: Instance,
    node: Option<u32>,
    functions: &mut Vec<Function>,
    timings: Option<&mut LoweringTimings>,
) -> Record {
    let body = session.body(instance.function);
    let first = functions.len();
    let linked = (node.zip(body)).and_then(|(node, body)| session.linked(node, body));
    let (name, reused) = match linked {
        Some(linked) => (reuse::InstanceName::Kept(linked as u32), Some(linked)),
        None => {
            let symbol = instance_symbol(ctx.hir, ctx.symbols, instance);
            let reused = body.and_then(|body| session.reusable(&symbol, body));
            (reuse::InstanceName::Made(symbol), reused)
        }
    };
    match (reused, &session.previous) {
        (Some(reused), Some(previous)) => {
            let names = &previous.table.names;
            let entries = previous.functions(reused);
            functions.extend(entries.map(|entry| summarized(names.get(entry as usize))));
        }
        _ => lower_instance(ctx, instance, functions, timings),
    }
    Record {
        name,
        body,
        reused: reused.map(|instance| instance as u32),
        functions: (functions.len() - first) as u8,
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
    // No scan has read an instance that the last build's graph describes.
    if ctx.mir.instance_body(items, sigs, instance).is_none()
        && !flux_mir::mono::is_builtin_shim(items, instance)
        && ctx.mir.deferred_error().is_some()
    {
        return;
    }
    let body = flux_mir::mono::body_of(ctx.hir, sigs, ctx.mir, instance);
    let body = ctx.flat_comparison(instance, body);
    let body = ctx.inline_small(instance, body);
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
    reuse: Option<(&reuse::Session<'_>, &[u32])>,
) -> (Vec<Chunk>, Part) {
    let (items, sigs) = (&inputs.hir.items, &inputs.typed.sigs);
    let _shapes = shapes::scope(sigs);
    let _queries = flux_solve::remember_solver_queries(items, sigs);
    let _fields = flux_solve::remember_field_types(sigs);
    let _headers = flux_solve::remember_impl_headers(items, sigs);
    let symbols = Symbols::new(naming, definitions);
    let names = |id: flux_hir::ConstId| items.const_name(id);
    let mut ctx = Ctx::new(inputs, &symbols, &names);
    let chunks = drain(&mut ctx, instances, next, None, reuse, &mut |_| {});
    let mut part = Part::take(&mut ctx);
    if ctx
        .compilation
        .is_some_and(|c| matches!(c.kind, OutputKind::Library(_)))
    {
        part.location_ends = library_ir::take_location_ends(&mut ctx);
    }
    part.named = symbols.instances.take();
    (chunks, part)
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
