//! A negative lookup for a changed free function. A check and a native build
//! can have different macro expansions, so each keeps its own evidence.

pub(crate) mod archive;
mod edit;
mod independent;
pub(crate) use independent::{Changes, Library, Proof, remember_producer, specialization_guard};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flux_hir::{FileId, ItemTree, flib::CrateIndices};
use flux_syntax::ast::{AstNode, Fn};

use super::check_delta;
use crate::flib::semantic::{self, Dependency, FreshArtifact};

pub fn enabled() -> bool {
    crate::session::daemon_serving() && std::env::var_os("FLUX_EXPERIMENT_UNUSED_EXPORTS").is_some()
}

struct Consumer {
    output: PathBuf,
    content: [u8; 32],
    hir: Box<[u8]>,
    libraries: Vec<([u8; 32], Box<str>)>,
}

static CHECK: Mutex<Option<Arc<Consumer>>> = Mutex::new(None);
static BUILD: Mutex<Option<Arc<Consumer>>> = Mutex::new(None);

pub(super) fn clear() {
    crate::session::reset(&CHECK);
    crate::session::reset(&BUILD);
    archive::clear();
    independent::clear();
}

fn slot(check: bool) -> &'static Mutex<Option<Arc<Consumer>>> {
    if check { &CHECK } else { &BUILD }
}

pub(super) fn remember(
    output: &Path,
    check: bool,
    content: [u8; 32],
    items: &ItemTree,
    indices: &CrateIndices,
    dependencies: &[Dependency],
) {
    let own = items.main_crate();
    let candidate = || {
        // Bound the retained text and avoid encoding large executables.
        let mut budget = 1024 * 1024usize;
        let mut libraries = Vec::new();
        for dep in dependencies {
            let [file] = dep.indices.files.as_slice() else {
                continue;
            };
            if items.crates[dep.krate.0 as usize].package.is_none() {
                continue;
            }
            let text = items.files.get(&FileId(*file))?.text();
            if text.len() > 64 * 1024 || text.len() > budget || !text.contains("pub fn") {
                continue;
            }
            budget -= text.len();
            libraries.push((dep.content, text.into()));
        }
        if libraries.is_empty() {
            return None;
        }
        for &file in &indices.files {
            budget = budget.checked_sub(items.files.get(&FileId(file))?.text().len())?;
        }
        let mut encoder = flux_hir::flib::Encoder::with_ids(
            semantic::artifact_ids(indices, own, dependencies).ok()?,
        );
        flux_hir::flib::write_items_with_indices(items, own, indices, &mut encoder).ok()?;
        let hir = encoder.into_bytes();
        (hir.len() <= 2 * 1024 * 1024).then(|| {
            Arc::new(Consumer {
                output: output.to_owned(),
                content,
                hir: hir.into_boxed_slice(),
                libraries,
            })
        })
    };
    let current = candidate();
    *slot(check).lock().expect("consumer cache poisoned") = current;
}

/// A fresh consumer using the old library cannot refer to this name. Its
/// exact HIR includes the original files, expanded files and macro tokens.
pub fn independent(
    output: &Path,
    check: bool,
    producer: &FreshArtifact,
    path: &Path,
    text: &str,
    edition: flux_syntax::Edition,
) -> Option<([u8; 32], String)> {
    let consumer = slot(check)
        .lock()
        .expect("consumer cache poisoned")
        .clone()?;
    if consumer.output != output || text.len() > 64 * 1024 {
        return None;
    }
    let (_, before) = consumer
        .libraries
        .iter()
        .find(|(hash, _)| producer.matches_content(*hash))?;
    // The saved diagnostic source must be this exact physical input.
    let baseline = producer.snapshot()?;
    if baseline
        .clone()
        .with_edit(path, crate::flib::digest(before.as_bytes()))
        .as_ref()
        != Some(baseline)
    {
        return None;
    }
    let name = changed_export(before, text, edition)?;
    memchr::memmem::find(&consumer.hir, name.as_bytes())
        .is_none()
        .then_some((consumer.content, name))
}

pub(super) fn plain(f: Fn<'_>) -> bool {
    f.attrs().next().is_none()
        && f.abi().is_none()
        && f.default_token().is_none()
        && f.safe_token().is_none()
        && f.unsafe_token().is_none()
        && f.body().is_some()
        && check_delta::function_syntax(f, true)
}

/// Compare one-file libraries made of free functions. No attributes, macros,
/// imports or impls can introduce other references or implicit exports.
fn changed_export(before: &str, after: &str, edition: flux_syntax::Edition) -> Option<String> {
    let old = flux_syntax::parse_source_text_with_edition(before.into(), edition);
    let new = flux_syntax::parse_source_text_with_edition(after.into(), edition);
    if !old.errors().is_empty() || !new.errors().is_empty() {
        return None;
    }
    let mut current = new.root().children();
    let mut changed = None;
    for item in old.root().children() {
        let f = Fn::cast(item)?;
        let g = Fn::cast(current.next()?)?;
        if !plain(f) || !plain(g) {
            return None;
        }
        if f.syntax().text() == g.syntax().text() {
            continue;
        }
        let name = f.name()?.text();
        if changed.is_some()
            || name != g.name()?.text()
            || f.visibility()?.syntax().text() != "pub"
            || g.visibility()?.syntax().text() != "pub"
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        let left = f.syntax().text_range();
        let right = g.syntax().text_range();
        let prefix = &before[..left.start() as usize];
        let suffix = &before[left.end() as usize..];
        if prefix != &after[..right.start() as usize]
            || suffix != &after[right.end() as usize..]
            || prefix.contains(name)
            || suffix.contains(name)
            || (!suffix.trim().is_empty() && check_delta::change_range(before, after).is_none())
        {
            return None;
        }
        changed = Some(name.to_owned());
    }
    current.next().is_none().then_some(changed)?
}
