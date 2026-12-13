//! Reuse the non-entry objects of a debug specialization probe. The final
//! import may change when it contributes only ordinary native functions.
//! Excluding it from the ID map makes a reference in retained code a miss.

use std::path::Path;
use std::sync::Mutex;

use flux_hir::{
    FunctionId,
    flib::{Encode, Encoder, Positions, SourceLines},
};
use flux_syntax::ast::{AstNode, Fn};

use super::DemandSpecialization;
use crate::{BuildOptions, backend_units::ObjectFile};

struct Saved {
    key: [u8; 32],
    files: Vec<ObjectFile>,
}

static LAST: Mutex<Option<Saved>> = Mutex::new(None);

pub(super) fn clear() {
    crate::session::reset(&LAST);
}

pub(super) struct Candidate {
    key: [u8; 32],
    entry: FunctionId,
}

pub(super) fn enabled(options: BuildOptions) -> bool {
    !options.optimized()
        && crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_ENTRY_PROBE").is_some()
        && std::env::var_os("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT").is_some()
}

pub(super) fn candidate(
    demand: &DemandSpecialization<'_>,
    output: &Path,
    calls: &std::collections::HashSet<String>,
) -> Option<Candidate> {
    let config = demand.entry_configuration.as_ref()?;
    let (hir, typed, mir) = demand.codegen;
    let items = &hir.items;
    let own = items.main_crate();
    let (leaf, prefix) = demand.imports.split_last()?;
    let leaf_crate = &items.crates[leaf.krate.0 as usize];
    // Bound the work spent proving a hit on large executables.
    let size = demand.indices.files.iter().try_fold(0usize, |n, &file| {
        n.checked_add(items.files.get(&flux_hir::FileId(file))?.text().len())
    })?;
    if size > 1024 * 1024 || demand.indices.functions.len() > 4096 {
        return None;
    }
    let [file] = leaf.indices.files.as_slice() else {
        return None;
    };
    let text = items.files.get(&flux_hir::FileId(*file))?.text();
    if text.len() > 64 * 1024
        || leaf_crate.package.is_none()
        || !leaf.indices.impls.is_empty()
        || leaf.indices.modules.len() != 1
        || leaf.indices.functions.is_empty()
        || !leaf.indices.type_aliases.is_empty()
        || !leaf.indices.macros.is_empty()
        || !leaf.indices.structs.is_empty()
        || !leaf.indices.traits.is_empty()
        || !leaf.indices.consts.is_empty()
    {
        return None;
    }
    let parsed = flux_syntax::parse_source_text_with_edition(text.into(), leaf_crate.edition);
    if !parsed.errors().is_empty()
        || parsed.root().children().count() != leaf.indices.functions.len()
        || parsed
            .root()
            .tokens()
            .any(|token| token.kind() == flux_syntax::SyntaxKind::IMPL_KW)
        || !parsed.root().children().all(|item| {
            Fn::cast(item).is_some_and(|function| {
                super::unused_exports::plain(function)
                    && function.generic_param_list().is_none()
                    && function.where_clause().is_none()
            })
        })
    {
        return None;
    }
    let entry = demand
        .indices
        .functions
        .iter()
        .copied()
        .map(FunctionId::from_raw)
        .find(|&id| {
            let f = &items.functions[id];
            f.loc.module == items.module_of(own)
                && f.name.as_str() == items.entry_function_name(own)
                && f.owner.is_none()
        })?;
    if items.uses_native_entry(own) || !mir.bodies.contains(entry) {
        return None;
    }
    let mut key = blake3::Hasher::new();
    key.update(&demand.dependencies.entry_prefix(leaf.hash)?);
    key.update(output.as_os_str().as_encoded_bytes());
    key.update(config);
    let mut hashes = demand.compilation.crate_hashes.to_vec();
    hashes.iter_mut().find(|(id, _)| *id == leaf.krate)?.1 = [0; 32];
    let mut symbols = blake3::Hasher::new();
    super::hash_symbols(&mut symbols, calls);
    key.update(&super::specialization_executable_inputs(
        flux_codegen::Compilation {
            crate_hashes: &hashes,
            ..demand.compilation
        },
        symbols.finalize().into(),
    ));
    key.update(leaf_crate.package.as_ref()?.as_bytes());

    // The extern declaration needs a crate and a module. Deliberately
    // provide no IDs for the leaf's functions. Even a reference in a
    // closure, a const or a function pointer must invalidate the proof.
    let mut ids = flux_hir::flib::IdMap::for_dependencies(demand.imports.len()).ok()?;
    demand.indices.add_mapping(&mut ids, own, 0).ok()?;
    for (i, dep) in prefix.iter().enumerate() {
        dep.indices
            .add_mapping(&mut ids, dep.krate, (i + 1) as u32)
            .ok()?;
    }
    let mut modules = leaf.indices.clone();
    modules.functions.clear();
    modules
        .add_mapping(&mut ids, leaf.krate, demand.imports.len() as u32)
        .ok()?;
    let mut e = Encoder::with_ids(ids);
    e.positions = Positions::Omitted;
    let (body, _) = hir.bodies.get(entry)?;
    e.closure_ordinals = Some((
        entry,
        body.exprs
            .iter()
            .filter_map(|(expr, node)| {
                matches!(node, flux_hir::Expr::Closure { .. }).then_some(expr)
            })
            .collect(),
    ));
    flux_hir::flib::write_items_with_indices(items, own, demand.indices, &mut e).ok()?;
    typed.sigs.encode_flib(&mut e).ok()?;
    let lines = std::sync::Arc::new(SourceLines::new(items, &demand.indices.files));
    mir.encode_interface(
        &mut e,
        |f| f != entry,
        |_| true,
        None,
        |owner, _| {
            let file = match owner {
                flux_ty::ClosureOwner::Function(f) => items.functions[f].loc.file,
                flux_ty::ClosureOwner::Const(c) => items.consts[c].loc.file,
            };
            Positions::Lines(lines.clone(), file)
        },
    )
    .ok()?;
    for &id in &demand.indices.functions {
        let function = &items.functions[FunctionId::from_raw(id)];
        if function.track_caller {
            e.positions = Positions::Lines(lines.clone(), function.loc.file);
            function.def_range.encode(&mut e).ok()?;
        }
    }
    e.positions = Positions::Omitted;
    // Scan the entry, stopping at each concrete call. A different generic
    // instantiation, pointer conversion or additional root invalidates reuse.
    let reachable = flux_mir::mono::collect_linked_executable(
        hir,
        &typed.sigs,
        mir,
        &[],
        &[],
        Some(&|i| i.function != entry),
    )
    .ok()?;
    if !reachable.const_values.is_empty() {
        return None;
    }
    for i in &reachable.instances {
        if items.modules[items.functions[i.function].loc.module].krate == leaf.krate {
            if !i.args.is_empty() || reachable.reified.contains(i) {
                return None;
            }
            continue;
        }
        i.function.encode(&mut e).ok()?;
        i.args.encode(&mut e).ok()?;
        reachable.reified.contains(i).encode(&mut e).ok()?;
    }
    key.update(&e.into_bytes());
    Some(Candidate {
        key: key.finalize().into(),
        entry,
    })
}

impl Candidate {
    pub(super) fn remember(&self, files: &[ObjectFile], typed: &flux_ty::TypedFile) {
        if typed
            .sigs
            .type_ids
            .observes_closure(flux_ty::ClosureOwner::Function(self.entry))
        {
            return;
        }
        if let Some((_, rest)) = files.split_last()
            && !rest.is_empty()
        {
            *LAST.lock().expect("entry probe cache poisoned") = Some(Saved {
                key: self.key,
                files: rest.to_vec(),
            });
        }
    }

    pub(super) fn rebuild(
        &self,
        demand: &DemandSpecialization<'_>,
        target: flux_codegen::Target,
        options: BuildOptions,
    ) -> Option<(Vec<Vec<u8>>, Vec<ObjectFile>)> {
        let mut files = LAST
            .lock()
            .expect("entry probe cache poisoned")
            .as_ref()
            .filter(|saved| saved.key == self.key)?
            .files
            .clone();
        let mut objects = crate::artifact_cache::read_relink_objects(&files)?;
        let (hir, typed, mir) = demand.codegen;
        let mut module = flux_codegen::lower_native_entry(
            hir,
            typed,
            mir,
            flux_codegen::Compilation {
                required_functions: &[],
                required_instances: &[],
                ..demand.compilation
            },
            self.entry,
            options.object_options().optimization,
            crate::builtins::native_ordinals(),
        )?;
        let entry = flux_codegen::compile_unit(
            &mut module,
            &Default::default(),
            target,
            options.object_options(),
        )
        .ok()?;
        let path = files.first()?.0.parent()?.join("entry.o");
        crate::flib::write_cache(&path, &entry).ok()?;
        files.push((path, *blake3::hash(&entry).as_bytes()));
        objects.push(entry);
        Some((objects, files))
    }
}
