//! A bounded cache for successful monomorphization of a debug library.

use std::sync::{Arc, Mutex};

use flux_hir::flib::{CrateIndices, Encode, Encoder, Error, Positions};
use flux_hir::{ConstId, Diagnostic, FunctionId, Hir};
use flux_mir::FileMir;
use flux_mir::mono::{Collected, Instance};
use flux_ty::Signatures;

use super::library_ir::{AnalysisKey, LibraryEdit};

struct Snapshot {
    key: [u8; 32],
    collected: Arc<Collected>,
    functions: Vec<FunctionId>,
}

static LAST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);
const MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct Inputs<'a> {
    pub(super) reachability: [u8; 32],
    pub(super) indices: &'a CrateIndices,
    pub(super) roots: &'a [Instance],
    pub(super) statics: &'a [ConstId],
    pub(super) edit: Option<&'a LibraryEdit>,
    pub(super) timings: bool,
}

pub(super) struct Collection {
    pub(super) collected: Arc<Collected>,
    pub(super) reused: bool,
    pub(super) key: Option<AnalysisKey>,
}

pub(super) fn get(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    inputs: &Inputs<'_>,
    collect: impl FnOnce() -> Result<Collected, Diagnostic>,
) -> Result<Collection, Diagnostic> {
    let key = key(mir, sigs, inputs).ok();
    let previous = key.and_then(|key| {
        LAST.lock()
            .expect("library collection cache poisoned")
            .as_ref()
            .filter(|cached| cached.key == key.digest)
            .cloned()
    });
    if let Some(previous) = previous
        && previous.functions.iter().all(|&function| {
            // The normal scan opens deferred templates before codegen uses them.
            mir.function_body(&hir.items, sigs, function).is_ok()
        })
        && mir.deferred_error().is_none()
    {
        return Ok(Collection {
            collected: previous.collected.clone(),
            reused: true,
            key,
        });
    }
    let collected = Arc::new(collect()?);
    // Bound the vector and allow for the hash table's unused buckets and
    // control bytes. Evaluated constants can hold arbitrarily large values.
    let bytes = collected.instances.capacity() * size_of::<Instance>()
        + collected.reified.capacity() * 2 * (size_of::<Instance>() + 1);
    if let Some(key) = key
        && bytes < MAX_RETAINED_BYTES
        && collected.const_values.is_empty()
        && mir.deferred_error().is_none()
    {
        let mut functions: Vec<_> = collected
            .instances
            .iter()
            .map(|instance| instance.function)
            .collect();
        functions.sort_unstable();
        functions.dedup();
        functions.shrink_to_fit();
        if bytes + functions.capacity() * size_of::<FunctionId>() <= MAX_RETAINED_BYTES {
            *LAST.lock().expect("library collection cache poisoned") = Some(Arc::new(Snapshot {
                key: key.digest,
                collected: Arc::clone(&collected),
                functions,
            }));
        }
    }
    Ok(Collection {
        collected,
        reused: false,
        key,
    })
}

fn key(mir: &FileMir, sigs: &Signatures, inputs: &Inputs<'_>) -> Result<AnalysisKey, Error> {
    let mut e = Encoder::new();
    e.positions = Positions::Omitted;
    // The reachability key binds declarations, signatures, checked constants,
    // closures and const-function bodies, plus exact dependency artifacts.
    e.write(&inputs.reachability);
    inputs.roots.encode(&mut e)?;
    inputs.statics.encode(&mut e)?;
    let context = crate::digest::digest(&e.into_bytes());
    let encode_body =
        |body: &_, e: &mut Encoder| flux_mir::mono::encode_collection_inputs(body, sigs, e);
    if let Some(key) = inputs.edit.and_then(|edit| {
        edit.analysis()?
            .collection
            .after_edit(context, edit, mir, encode_body)
    }) {
        if inputs.timings {
            eprintln!("reused monomorphization inputs after checking the edited function");
        }
        return Ok(key);
    }

    let mut e = Encoder::new();
    e.positions = Positions::Omitted;
    e.write(&context);
    for &id in &inputs.indices.functions {
        let body = mir.bodies.get(FunctionId::from_raw(id));
        body.is_some().encode(&mut e)?;
        if let Some(body) = body {
            encode_body(body, &mut e)?;
        }
    }
    Ok(AnalysisKey {
        context,
        digest: crate::digest::digest(&e.into_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_preserves_calls_and_inline_constants() {
        let key_of = |body: &str| {
            let source = format!(
                "pub fn answer(x: u32) -> u32 {{ {body} }}
                 fn double(x: u32) -> u32 {{ x * 2 }}"
            );
            let (_, _, hir) = flux_hir::lower_text("collection.rs", &source);
            let typed = flux_mir::check_file(&hir);
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(hir.diagnostics.is_empty());
            assert!(typed.diagnostics.is_empty());
            assert!(mir.diagnostics.is_empty());
            let indices = CrateIndices::collect(&hir.items, hir.items.main_crate());
            key(
                &mir,
                &typed.sigs,
                &Inputs {
                    reachability: [1; 32],
                    indices: &indices,
                    roots: &[],
                    statics: &[],
                    edit: None,
                    timings: false,
                },
            )
            .unwrap()
            .digest
        };
        assert_eq!(key_of("x + 1"), key_of("x + 2"));
        assert_eq!(key_of("x + 1"), key_of("x + 1 + 2"));
        assert_ne!(key_of("x + 1"), key_of("double(x)"));
        assert_ne!(key_of("x + const { 1 }"), key_of("x + const { 2 }"));
    }
}
