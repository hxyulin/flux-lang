//! One prior successful check, for edits that leave the crate interface intact.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flux_hir::{ConstId, FileId, FunctionId, Hir, SourceDb, Visibility};
use flux_mir::{
    BinOp, Constant, FileMir, LocalKind, Operand, Rvalue, StatementKind, TerminatorKind, eval,
    imported::ImportedMir,
};
use flux_syntax::ast::{self, AstNode, Attr, Fn};
use flux_syntax::{Edition, SyntaxKind, TextRange};
use flux_ty::{IntTy, TypedFile};

use crate::flib::executable::Stamp;
use crate::flib::freshness::{CheckedSources, Snapshot};
use crate::flib::semantic::{self, ArchiveRead, CheckedArtifacts, DependencyInputs};

use super::{ExternalLibraries, FreshnessInputs};

static LAST: Mutex<Option<CheckedCrate>> = Mutex::new(None);

pub(super) fn clear() {
    crate::session::reset(&LAST);
}

pub(super) fn enabled() -> bool {
    crate::session::daemon_serving() && std::env::var_os("FLUX_EXPERIMENT_BODY_DELTA").is_some()
}

pub(super) fn retained_output() -> Option<PathBuf> {
    if !enabled() {
        return None;
    }
    LAST.lock()
        .expect("body check cache poisoned")
        .as_ref()
        .map(|last| last.output.clone())
}

/// Confirms that the exact archive came from a warning-free check in this
/// daemon. Warning sidecars may be absent or out of date.
pub(super) fn retained_clean_archive(output: &Path, content: [u8; 32]) -> bool {
    LAST.lock()
        .expect("body check cache poisoned")
        .as_ref()
        .is_some_and(|last| last.output == output && last.content == content)
}

/// A placement hint only. A build still checks the function and compiles
/// every unit whose code differs from its cached object.
pub(super) fn edited_function(output: &Path, hir: &Hir) -> Option<FunctionId> {
    let last = LAST.lock().expect("body check cache poisoned");
    let last = last.as_ref().filter(|last| last.output == output)?;
    let edit = last.last_edit.as_ref()?;
    let id = edit.function;
    hir.bodies.get(id)?;
    let function = &hir.items.functions[id];
    let file = hir.items.files.get(&function.loc.file)?;
    (function.name == last.hir.items.functions[id].name
        && std::env::current_dir().ok()?.join(&file.path) == edit.path
        && crate::flib::digest(file.text().as_bytes()) == edit.digest)
        .then_some(id)
}

struct CheckedCrate {
    output: PathBuf,
    content: [u8; 32],
    checksum: Vec<u8>,
    freshness: Snapshot,
    db: Option<SourceDb>,
    hir: Hir,
    typed: TypedFile,
    values: FileMir,
    imported: Arc<ImportedMir>,
    functions: BTreeMap<PathBuf, Vec<FunctionId>>,
    arguments: BTreeMap<FunctionId, Vec<RuntimeArgument>>,
    const_positions: BTreeMap<FileId, u32>,
    dependency_stamps: Option<Vec<(PathBuf, Stamp)>>,
    dependency_configuration: Option<DependencyConfiguration>,
    last_edit: Option<CheckedEdit>,
    last_body: Option<(PathBuf, [u8; 32])>,
    executable_suffix: Option<Arc<CheckedSuffix>>,
}

struct DependencyConfiguration {
    externs: Vec<(String, PathBuf)>,
    identities: semantic::DependencyIdentities,
}

struct CheckedEdit {
    path: PathBuf,
    digest: [u8; 32],
    function: FunctionId,
    other_inputs: Option<CheckedSources>,
}

impl CheckedEdit {
    fn changed_path(&mut self) -> Option<&Path> {
        if self.other_inputs.as_ref()?.is_current() {
            return Some(&self.path);
        }
        self.other_inputs = None;
        None
    }
}

pub(super) struct RetainedInputs {
    pub output: PathBuf,
    pub content: [u8; 32],
    pub checksum: Vec<u8>,
    pub freshness: Snapshot,
}

pub(super) fn cacheable(hir: &Hir, files: &[u32]) -> bool {
    let own = hir.items.main_crate();
    if hir.items.crates[own.0 as usize]
        .with_tracked_inputs(|trace| !trace.files.is_empty() || !trace.macro_outputs.is_empty())
    {
        return false;
    }
    // A body edit can remove something that fulfilled an expectation.
    !files.iter().any(|&raw| {
        hir.items.files.get(&FileId(raw)).is_some_and(|file| {
            file.parse
                .root()
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::ATTR)
                .any(|attr| {
                    attr.tokens()
                        .any(|token| token.text().trim_start_matches("r#") == "expect")
                })
        })
    })
}

#[derive(Clone, Copy)]
enum ArgumentSite {
    Direct(u32),
    Binary {
        statement: u32,
        op: BinOp,
        other: u128,
        right: bool,
    },
}

pub(super) struct RuntimeArgument {
    range: TextRange,
    ty: IntTy,
    block: flux_mir::BasicBlock,
    site: ArgumentSite,
}

pub(super) struct ArgumentEdit {
    block: flux_mir::BasicBlock,
    site: ArgumentSite,
    range: TextRange,
    value: u128,
}

impl ArgumentEdit {
    /// A native build lowered the new source again. Check that its only
    /// changed expression is the exact argument proved by the old build.
    pub(super) fn apply(
        self,
        body: &mut flux_mir::Body,
        old: &flux_hir::Body,
        new: &flux_hir::Body,
        map: &flux_hir::BodySourceMap,
    ) -> Option<flux_mir::Body> {
        if old.exprs.len() != new.exprs.len() {
            return None;
        }
        let mut changed = new
            .exprs
            .iter()
            .filter(|(id, expr)| old.exprs[*id] != **expr);
        let (
            id,
            flux_hir::Expr::Literal(flux_hir::Literal::Int {
                value,
                suffix: None,
            }),
        ) = changed.next()?
        else {
            return None;
        };
        if *value != self.value || map.exprs.get(id)? != &self.range || changed.next().is_some() {
            return None;
        }
        let flux_hir::Expr::Literal(flux_hir::Literal::Int {
            value: before,
            suffix: None,
        }) = old.exprs[id]
        else {
            return None;
        };

        let previous = body.clone();
        let block = &mut body.blocks[self.block];
        let operand = match self.site {
            ArgumentSite::Direct(index) => {
                let TerminatorKind::Call { args, .. } = &mut block.terminator.kind else {
                    return None;
                };
                args.get_mut(index as usize)?
            }
            ArgumentSite::Binary {
                statement, right, ..
            } => {
                let statement = block.statements.get_mut(statement as usize)?;
                let StatementKind::Assign(_, Rvalue::BinaryOp(_, left, rhs)) = &mut statement.kind
                else {
                    return None;
                };
                if right { rhs } else { left }
            }
        };
        let Operand::Const(Constant::Int { bits, .. }) = operand else {
            return None;
        };
        if *bits != before {
            return None;
        }
        *bits = self.value;
        Some(previous)
    }
}

impl RuntimeArgument {
    pub(super) fn edit(&self, text: &str, edit: SourceEdit) -> Option<ArgumentEdit> {
        // Keeping the width fixed preserves all source positions. A decimal
        // argument within its inferred range cannot affect inference,
        // borrowing or constant evaluation in the caller.
        let range = edit.resize(self.range)?;
        if range != self.range {
            return None;
        }
        let digits = &text[range];
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value = digits.parse::<u128>().ok()?;
        if value > self.ty.max() {
            return None;
        }
        if let ArgumentSite::Binary {
            op, other, right, ..
        } = self.site
        {
            // A valid literal can still make the operation overflow. Use the
            // same checked arithmetic as the MIR lints, in source order.
            let int = |bits| eval::Value::Int { bits, ty: self.ty };
            let (lhs, rhs) = if right {
                (other, value)
            } else {
                (value, other)
            };
            eval::binary(op, &int(lhs), &int(rhs)).ok()?;
        }
        Some(ArgumentEdit {
            block: self.block,
            site: self.site,
            range,
            value,
        })
    }
}

fn decimal_range(expr: ast::Expr<'_>, bits: u128) -> Option<TextRange> {
    let ast::Expr::Literal(lit) = expr else {
        return None;
    };
    let token = lit.value()?;
    (lit.attrs().next().is_none()
        && token.kind() == SyntaxKind::INT_NUMBER
        && token.text().bytes().all(|b| b.is_ascii_digit())
        && token.text().parse::<u128>() == Ok(bits))
    .then(|| token.text_range())
}

/// The call must consume the exact temporary assigned by one primitive
/// operation. Division and shifts can also generate checks in other blocks.
fn binary_argument(
    body: &flux_mir::Body,
    block: flux_mir::BasicBlock,
    expr: ast::BinExpr<'_>,
    place: &flux_mir::Place,
) -> Option<[RuntimeArgument; 2]> {
    if !place.projection.is_empty()
        || body.locals[place.local].kind != LocalKind::Temp
        || expr.attrs().next().is_some()
    {
        return None;
    }
    let op = match expr.op_kind()? {
        ast::BinaryOp::Arith(ast::ArithOp::Add) => BinOp::Add,
        ast::BinaryOp::Arith(ast::ArithOp::Sub) => BinOp::Sub,
        ast::BinaryOp::Arith(ast::ArithOp::Mul) => BinOp::Mul,
        _ => return None,
    };
    let (index, statement) = body.blocks[block]
        .statements
        .iter()
        .enumerate()
        .rev()
        .find(|(_, s)| matches!(&s.kind, StatementKind::Assign(dest, _) if dest == place))?;
    let StatementKind::Assign(
        _,
        Rvalue::BinaryOp(
            actual,
            Operand::Const(Constant::Int { bits: lhs, ty }),
            Operand::Const(Constant::Int {
                bits: rhs,
                ty: rhs_ty,
            }),
        ),
    ) = &statement.kind
    else {
        return None;
    };
    if *actual != op
        || ty != rhs_ty
        || statement.range != expr.syntax().text_range()
        || *lhs > ty.max()
        || *rhs > ty.max()
    {
        return None;
    }
    let statement = index.try_into().ok()?;
    let argument = |range, other, right| RuntimeArgument {
        range,
        ty: *ty,
        block,
        site: ArgumentSite::Binary {
            statement,
            op,
            other,
            right,
        },
    };
    Some([
        argument(decimal_range(expr.lhs()?, *lhs)?, *rhs, false),
        argument(decimal_range(expr.rhs()?, *rhs)?, *lhs, true),
    ])
}

/// Only record literals that feed an ordinary runtime call.
/// Matching the original call and its argument list excludes generated
/// expressions, const arguments and literals inside macro token trees.
pub(super) fn runtime_arguments(
    hir: &Hir,
    mir: &FileMir,
    id: FunctionId,
    function: Fn<'_>,
) -> Option<Vec<RuntimeArgument>> {
    // Public edits always go through inference and MIR checks.
    if matches!(hir.items.functions[id].loc.vis, Visibility::Public) {
        return None;
    }
    let body = mir.bodies.get(id)?;
    let mut calls = BTreeMap::new();
    for (block_id, block) in body.blocks.iter() {
        let TerminatorKind::Call { func, args, .. } = &block.terminator.kind else {
            continue;
        };
        let target = &hir.items.functions[*func];
        if target.is_const
            || target.const_unstable
            || target.intrinsic.is_some()
            || !target.legacy_const_generics.is_empty()
            || target.owner.is_some()
            || args.is_empty()
        {
            continue;
        }
        // A repeated span cannot identify a single MIR call. Other calls
        // in the same function still have unambiguous source locations.
        calls
            .entry(block.terminator.range)
            .and_modify(|entry| *entry = None)
            .or_insert(Some((block_id, args)));
    }
    if calls.is_empty() {
        return None;
    }
    let mut literals = Vec::new();
    for call in function
        .body()?
        .syntax()
        .descendants()
        .filter_map(ast::CallExpr::cast)
    {
        let Some(&Some((block, args))) = calls.get(&call.syntax().text_range()) else {
            continue;
        };
        let list = call.arg_list()?;
        if !matches!(call.expr(), Some(ast::Expr::PathExpr(_))) || list.args().count() != args.len()
        {
            continue;
        }
        for (index, (expr, operand)) in list.args().zip(args.iter()).enumerate() {
            if let Operand::Const(Constant::Int { ty, bits }) = operand
                && let Some(range) = decimal_range(expr, *bits)
            {
                literals.push(RuntimeArgument {
                    range,
                    ty: *ty,
                    block,
                    site: ArgumentSite::Direct(index.try_into().ok()?),
                });
            } else if let (ast::Expr::BinExpr(binary), Operand::Copy(place) | Operand::Move(place)) =
                (expr, operand)
                && let Some(pair) = binary_argument(body, block, binary, place)
            {
                literals.extend(pair);
            }
        }
    }
    (!literals.is_empty()).then_some(literals)
}

pub(super) fn eligible(hir: &Hir, data: &flux_hir::Function) -> bool {
    data.has_body
        && !data.is_const
        && !data.const_unstable
        && !data.is_async
        && !data.is_naked
        && !data.is_extern
        && data.derived.is_none()
        && data.ctor.is_none()
        && data.owner.is_none()
        && hir.items.modules[data.loc.module].block.is_none()
        && data.generics.is_empty()
        && data.opaques.is_empty()
        // The implementation of an ordinary public free function cannot
        // affect caller types. Keep exported templates on the full path.
        && (!matches!(data.loc.vis, Visibility::Public)
            || data.inline.is_none()
                && std::env::var_os("FLUX_EXPERIMENT_PUBLIC_BODY_CHECK").is_some())
}

enum Region {
    Verified(FunctionId),
    Body(FunctionId, TextRange, TextRange, Edition),
}

pub(super) fn save(
    input: RetainedInputs,
    db: SourceDb,
    mut hir: Hir,
    mut typed: TypedFile,
    mir: FileMir,
    imported: Arc<ImportedMir>,
    indices: flux_hir::flib::CrateIndices,
) {
    if !typed.warnings.is_empty() || !mir.warnings.is_empty() || !cacheable(&hir, &indices.files) {
        return;
    }
    // Const bodies may read their caller location on demand in a dependent
    // crate. Include bodies that did not run during this check.
    let const_functions = indices.functions.iter().map(|&id| {
        let function = &hir.items.functions[FunctionId::from_raw(id)];
        (
            function.loc.file,
            function.item_range.end(),
            function.has_body && (function.is_const || function.const_unstable),
        )
    });
    let constants = indices.consts.iter().map(|&id| {
        let constant = &hir.items.consts[ConstId::from_raw(id)];
        (
            constant.loc.file,
            constant.item_range.end(),
            constant.has_body,
        )
    });
    let mut const_positions = BTreeMap::new();
    for (file, end, has_body) in const_functions.chain(constants) {
        if has_body {
            let last = const_positions
                .entry(hir.items.real_file(file))
                .or_insert(end);
            *last = (*last).max(end);
        }
    }
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    // Keep all function ranges for a path, even in expansions. A source
    // file may have been loaded into more than one module.
    let mut functions = BTreeMap::<_, Vec<_>>::new();
    let mut arguments = BTreeMap::new();
    for raw in indices.functions {
        let id = FunctionId::from_raw(raw);
        if let Some(file) = hir.items.files.get(&hir.items.functions[id].loc.file) {
            functions.entry(cwd.join(&file.path)).or_default().push(id);
            let data = &hir.items.functions[id];
            if eligible(&hir, data)
                && file.expansion_of.is_none()
                && let Some(function) = Fn::cast(file.parse.tree().node(data.node))
                && let Some(literals) = runtime_arguments(&hir, &mir, id, function)
            {
                arguments.insert(id, literals);
            }
        }
    }
    hir.bodies = Default::default();
    typed.bodies = Default::default();
    typed.consts = Default::default();
    let db = std::env::var_os("FLUX_EXPERIMENT_CHECK_ADDITIONS")
        .is_some()
        .then_some(db);
    let values = FileMir {
        panic_strategy: mir.panic_strategy,
        const_values: mir.const_values,
        discriminants: mir.discriminants,
        ..FileMir::default()
    };
    let previous = LAST
        .lock()
        .expect("body check cache poisoned")
        .replace(CheckedCrate {
            output: input.output,
            content: input.content,
            checksum: input.checksum,
            freshness: input.freshness,
            db,
            hir,
            typed,
            values,
            imported,
            functions,
            arguments,
            const_positions,
            dependency_stamps: None,
            dependency_configuration: None,
            last_edit: None,
            last_body: None,
            executable_suffix: None,
        });
    drop(previous);
}

pub enum Edit {
    Body(String),
    FreshSuffix,
    Addition(Box<AddedFunction>, Option<Box<str>>),
}

#[derive(Clone)]
pub struct AddedFunction {
    pub name: String,
    pub path: PathBuf,
    pub digest: [u8; 32],
    pub baseline: Snapshot,
    pub prefix_digest: [u8; 32],
    pub prior_body: Option<[u8; 32]>,
    pub prefix: Option<Arc<str>>,
    suffix: Option<Arc<CheckedSuffix>>,
}

struct ProposedAddition {
    name: String,
    declaration: Option<Box<str>>,
    prefix_digest: [u8; 32],
    prefix: Option<Arc<str>>,
    suffix: Option<Arc<CheckedSuffix>>,
}

/// Already checked executable-only additions. They are absent from the
/// archived declarations, so isolation requires identical bytes and source
/// positions, and queries that would need their names fall back to a full check.
struct CheckedSuffix {
    path: PathBuf,
    bytes: Box<str>,
    names: Vec<String>,
    prefix_len: usize,
    prefix_lines: usize,
}

impl CheckedSuffix {
    fn split<'a>(&self, path: &Path, text: &'a str) -> Option<(&'a str, &'a str)> {
        if self.path != path {
            return None;
        }
        let prefix = text.get(..self.prefix_len)?;
        let rest = text
            .get(self.prefix_len..)?
            .strip_prefix(self.bytes.as_ref())?;
        (memchr::memchr_iter(b'\n', prefix.as_bytes()).count() == self.prefix_lines)
            .then_some((prefix, rest))
    }

    fn names_absent(&self, text: &str) -> bool {
        self.names
            .iter()
            .all(|name| memchr::memmem::find(text.as_bytes(), name.as_bytes()).is_none())
    }
}

pub fn remember_executable_addition(output: &Path, addition: &AddedFunction) {
    if let Some(last) = LAST
        .lock()
        .expect("body check cache poisoned")
        .as_mut()
        .filter(|last| last.output == output && last.freshness == addition.baseline)
    {
        last.executable_suffix = addition.suffix.clone();
    }
}

pub(super) fn check_addition(
    output: &Path,
    added: &AddedFunction,
    declaration: &str,
    report_timings: bool,
) -> Option<Snapshot> {
    let mut timings = crate::build::Timings::new(report_timings, "isolated addition elapsed");
    let last = LAST.lock().expect("body check cache poisoned");
    let last = last
        .as_ref()
        .filter(|last| last.output == output && last.freshness == added.baseline)?;
    let db = last.db.as_ref()?;
    let from = last.hir.items.counts();
    let (items, id, body) = timings.time("lower added function", || {
        last.hir.items.with_appended_function(
            db,
            declaration,
            flux_intern::Symbol::intern(&added.name),
        )
    })?;
    if !body.diagnostics.is_empty() {
        return None;
    }
    let seed = &last.typed.sigs;
    let lens = flux_ty::ArrayLens::new(&seed.array_lens, &seed.arg_tys);
    let (sigs, diagnostics) = timings.time("check added signature", || {
        flux_ty::signatures_with_appended_function(&items, seed, from, &lens)
    });
    if !diagnostics.is_empty()
        || !lens.missing.borrow().is_empty()
        || !lens.new_arg_tys.borrow().is_empty()
    {
        return None;
    }
    let inference = timings.time("infer added function", || {
        flux_ty::infer_body(&items, &sigs, id, &body.body, &body.source_map)
    });
    let mut typed = TypedFile {
        sigs,
        bodies: Default::default(),
        consts: Default::default(),
        diagnostics: Vec::new(),
        warnings: Vec::new(),
    };
    let mut hir = Hir::from_checked_items(items);
    typed.bodies.insert(id, Arc::new(inference));
    hir.bodies.insert(id, (body.body, body.source_map));
    if !timings.time("check added MIR", || {
        flux_mir::check_isolated_function(&hir, &typed, id, &last.imported, &last.values)
    }) {
        return None;
    }
    added.baseline.clone().with_edit(&added.path, added.digest)
}

pub(super) fn check(
    input: &crate::build::SourceInput,
    output: &Path,
    libraries: ExternalLibraries<'_>,
    pending_proof: Option<&CheckedArtifacts>,
    configuration: impl FnOnce(
        Option<&semantic::DependencyIdentities>,
    ) -> Result<
        (FreshnessInputs, Option<semantic::DependencyIdentities>),
        String,
    >,
) -> Option<Edit> {
    let mut last = LAST.lock().expect("body check cache poisoned");
    let last = last.as_mut().filter(|last| last.output == output)?;
    if !libraries
        .cache?
        .read(output)
        .ok()?
        .matches_content(last.content)
    {
        return None;
    }
    let reuse = std::env::var_os("FLUX_EXPERIMENT_CHECK_DEPENDENCY_PROOF").is_some();
    let cached = last
        .dependency_configuration
        .as_ref()
        .filter(|_| reuse)
        .filter(|prior| prior.externs == libraries.externs)
        .filter(|_| {
            let Some((stamps, files)) = last
                .dependency_stamps
                .as_ref()
                .zip(libraries.dependency_files)
            else {
                return false;
            };
            stamps.len() == files.len()
                && stamps
                    .iter()
                    .zip(files)
                    .all(|((path, _), file)| path == *file)
        })
        .map(|prior| &prior.identities);
    let using_cached = cached.is_some();
    let ((configuration, dependency_hashes, _), resolved) = configuration(cached).ok()?;
    let known_edit = last.last_edit.as_mut().and_then(CheckedEdit::changed_path);
    let (path, text, digest) = last.freshness.edited_input(
        &configuration,
        &dependency_hashes,
        input.environment.as_ref(),
        known_edit,
    )?;
    let path = path.to_owned();
    let stripped = last.executable_suffix.as_ref().and_then(|suffix| {
        let (prefix, rest) = suffix.split(&path, &text)?;
        (rest.is_empty() && suffix.names_absent(prefix)).then_some(prefix)
    });
    let current = stripped.unwrap_or(&text);
    let dependencies_current =
        |last: &mut CheckedCrate| last.dependencies_current(libraries, using_cached, pending_proof);
    let checked = if stripped.is_some()
        && last.root_text().is_some_and(|old| old == current)
        && dependencies_current(last)
    {
        Edit::FreshSuffix
    } else if let Some(body) = last.check_body(path.clone(), current, digest, dependencies_current)
    {
        if std::env::var_os("FLUX_EXPERIMENT_ADDITION_RELINK").is_some() {
            last.last_body = Some((path.clone(), digest));
        }
        Edit::Body(body)
    } else {
        if std::env::var_os("FLUX_EXPERIMENT_CHECK_ADDITIONS").is_none()
            || !dependencies_current(last)
        {
            return None;
        }
        let addition = last.addition(input, &path, &text)?;
        Edit::Addition(
            Box::new(AddedFunction {
                name: addition.name,
                digest,
                baseline: last.freshness.clone(),
                prefix_digest: addition.prefix_digest,
                prior_body: last
                    .last_body
                    .as_ref()
                    .filter(|(old, _)| old == &path)
                    .map(|(_, digest)| *digest),
                path,
                prefix: addition.prefix,
                suffix: addition.suffix,
            }),
            addition.declaration,
        )
    };
    if reuse
        && let Some(identities) = resolved
        && last.dependency_stamps.is_some()
    {
        last.dependency_configuration = Some(DependencyConfiguration {
            externs: libraries.externs.to_vec(),
            identities,
        });
    }
    Some(checked)
}

impl CheckedCrate {
    fn root_text(&self) -> Option<&str> {
        let items = &self.hir.items;
        let root = items.module_of(items.main_crate());
        Some(items.files.get(&items.modules[root].file)?.text())
    }

    fn addition(
        &mut self,
        input: &crate::build::SourceInput,
        path: &Path,
        text: &str,
    ) -> Option<ProposedAddition> {
        if std::env::current_dir().ok()?.join(&input.file) != path {
            return None;
        }
        let parsed = flux_syntax::parse_source_text_with_edition(text.into(), input.edition);
        let function = Fn::cast(parsed.root().children().last()?)?;
        if !parsed.errors().is_empty()
            || function.visibility()?.syntax().text() != "pub"
            || function.abi().is_some()
            || function.default_token().is_some()
            || function.safe_token().is_some()
            || function.unsafe_token().is_some()
            || function.body().is_none()
            || !function_syntax(function, true)
        {
            return None;
        }
        // The graph proof scans the archived spelling of identifiers.
        let declaration = function.name()?;
        let name = declaration.text();
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return None;
        }
        let items = &self.hir.items;
        let root = items.module_of(items.main_crate());
        let file = items.files.get(&items.modules[root].file)?;
        if file.expansion_of.is_some() || file.path != input.file {
            return None;
        }
        let before = file.text();
        let physical_prefix = &text[..function.syntax().text_range().start() as usize];
        let suffix = self.executable_suffix.clone();
        let (prefix, retained) = if let Some(suffix) = &suffix {
            let (prefix, rest) = suffix.split(path, physical_prefix)?;
            // The declaration cannot refer to an earlier addition. Compare
            // its whole name so adding probe_10 after probe_1 stays isolated.
            // Keep scanning everything else, including attributes and calls.
            let range = declaration.syntax().text_range();
            if !rest.trim().is_empty()
                || !suffix.names_absent(prefix)
                || suffix.names.iter().any(|old| old == name)
                || !suffix.names_absent(&text[physical_prefix.len()..range.start() as usize])
                || !suffix.names_absent(&text[range.end() as usize..])
            {
                return None;
            }
            (
                prefix,
                &physical_prefix[..physical_prefix.len() - rest.len()],
            )
        } else {
            (physical_prefix, "")
        };
        let prefix = prefix.trim_end();
        let trimmed = before.trim_end();
        let project = std::env::var_os("FLUX_EXPERIMENT_PROJECT_ADDITION").is_some();
        let isolated = memchr::memmem::find(physical_prefix.as_bytes(), name.as_bytes()).is_none();
        // The rest of the file must match the baseline or qualify for the
        // same isolated body check used independently of an addition.
        let prefix = if prefix != trimmed {
            let mut prefix = prefix.to_owned();
            prefix.push_str(&before[trimmed.len()..]);
            let digest = crate::flib::digest(prefix.as_bytes());
            // The caller has already verified this request's dependencies.
            self.check_body(path.to_owned(), &prefix, digest, |_| true)?;
            prefix
        } else {
            before.to_owned()
        };
        let built_prefix = if suffix.is_some() { retained } else { &prefix };
        let updated_suffix = text
            .strip_prefix(&prefix)
            .filter(|bytes| {
                isolated
                    && bytes.len() <= 64 * 1024
                    && suffix.as_ref().is_none_or(|old| old.names.len() < 128)
            })
            .map(|bytes| {
                let mut names = suffix
                    .as_ref()
                    .map_or_else(Vec::new, |suffix| suffix.names.clone());
                names.push(name.to_owned());
                Arc::new(CheckedSuffix {
                    path: path.to_owned(),
                    bytes: bytes.into(),
                    names,
                    prefix_len: prefix.len(),
                    prefix_lines: memchr::memchr_iter(b'\n', prefix.as_bytes()).count(),
                })
            });
        // The old archive proves absence in the old body. The current body
        // must also be independent of how the new name will resolve.
        Some(ProposedAddition {
            name: name.to_owned(),
            declaration: isolated.then(|| function.syntax().text().into()),
            prefix_digest: crate::flib::digest(built_prefix.as_bytes()),
            prefix: (project && isolated && suffix.is_none()).then(|| Arc::from(prefix)),
            suffix: updated_suffix,
        })
    }

    fn check_body(
        &mut self,
        path: PathBuf,
        text: &str,
        digest: [u8; 32],
        dependencies_current: impl FnOnce(&mut Self) -> bool,
    ) -> Option<String> {
        let region = match &self.last_edit {
            Some(previous) if previous.path == path && previous.digest == digest => {
                Region::Verified(previous.function)
            }
            _ => self.region(&path, text)?,
        };
        let (id, item, block, edition) = match region {
            Region::Verified(id) => {
                if !dependencies_current(self) {
                    return None;
                }
                self.remember_edit(path, digest, id);
                return Some(self.hir.items.functions[id].name.to_string());
            }
            Region::Body(id, item, block, edition) => (id, item, block, edition),
        };
        let parse = flux_syntax::parse_source_text_with_edition(
            text.get(item.start() as usize..item.end() as usize)?.into(),
            edition,
        )
        .with_source_offset(item.start());
        let mut items = parse.root().children();
        let function = Fn::cast(items.next()?)?;
        if !parse.errors().is_empty()
            || items.next().is_some()
            || function.body()?.syntax().text_range() != block
            || !ordinary_syntax(function)
            || !dependencies_current(self)
        {
            return None;
        }
        let lowered = flux_hir::lower_function_body(function, &self.hir.items, id);
        if !lowered.diagnostics.is_empty() {
            return None;
        }
        let result = flux_ty::infer_body(
            &self.hir.items,
            &self.typed.sigs,
            id,
            &lowered.body,
            &lowered.source_map,
        );
        self.hir
            .bodies
            .insert(id, (lowered.body, lowered.source_map));
        self.typed.bodies.insert(id, Arc::new(result));
        let valid = flux_mir::check_isolated_function(
            &self.hir,
            &self.typed,
            id,
            &self.imported,
            &self.values,
        );
        self.hir.bodies.remove(id);
        self.typed.bodies.remove(id);
        if valid {
            self.remember_edit(path, digest, id);
        }
        valid.then(|| self.hir.items.functions[id].name.to_string())
    }

    fn remember_edit(&mut self, path: PathBuf, digest: [u8; 32], function: FunctionId) {
        let other_inputs = self
            .last_edit
            .take()
            .filter(|previous| previous.path == path)
            .and_then(|previous| previous.other_inputs)
            .or_else(|| {
                std::env::var_os("FLUX_EXPERIMENT_CHECK_EDIT_STAMPS")
                    .is_some()
                    .then(|| self.freshness.inputs_except(&path))
            });
        self.last_edit = Some(CheckedEdit {
            path,
            digest,
            function,
            other_inputs,
        });
    }

    fn dependencies_current(
        &mut self,
        libraries: ExternalLibraries<'_>,
        cached_configuration: bool,
        pending_proof: Option<&CheckedArtifacts>,
    ) -> bool {
        let Some(files) = libraries.dependency_files else {
            return false;
        };
        let closed = libraries
            .externs
            .iter()
            .all(|(_, path)| files.contains(&path.as_path()));
        // The scheduler enumerates the closed graph, including all direct
        // aliases. We only memoize a proof over that explicit set.
        if self.dependency_stamps.as_ref().is_some_and(|stamps| {
            stamps.len() == files.len()
                && closed
                && files
                    .iter()
                    .zip(stamps)
                    .all(|(&path, (cached_path, _))| path == cached_path)
                && (pending_proof.is_some_and(|proof| proof.covers_stamps(stamps))
                    || stamps.iter().all(|(path, stamp)| {
                        std::fs::metadata(path).is_ok_and(|meta| Stamp::of(&meta) == *stamp)
                    }))
        }) {
            return true;
        }
        // A changed stamp invalidates the configuration assembled from the
        // old identities too. The normal checker must resolve it afresh.
        if cached_configuration {
            return false;
        }
        let paths: Vec<_> = libraries
            .externs
            .iter()
            .map(|(_, path)| path.clone())
            .collect();
        let stamp_files = || {
            files
                .iter()
                .map(|&path| {
                    let stamp = Stamp::of(&std::fs::metadata(path).ok()?);
                    stamp.settled().then(|| (path.to_owned(), stamp))
                })
                .collect::<Option<Vec<_>>>()
        };
        let before = stamp_files();
        let Some(current) = semantic::embedded_hashes().ok().and_then(|known| {
            DependencyInputs::resolve(
                &paths,
                &known,
                Some(files),
                libraries.cache,
                ArchiveRead::Metadata,
            )
            .ok()
        }) else {
            return false;
        };
        if current.checksums() != self.checksum {
            return false;
        }
        self.dependency_stamps =
            before.filter(|before| closed && stamp_files().as_ref() == Some(before));
        true
    }

    fn region(&self, path: &Path, text: &str) -> Option<Region> {
        let functions = self.functions.get(path)?;
        let mut previous = None;
        for &id in functions {
            let data = &self.hir.items.functions[id];
            if !eligible(&self.hir, data) {
                continue;
            }
            let Some(file) = self.hir.items.files.get(&data.loc.file) else {
                continue;
            };
            if file.expansion_of.is_some() || file.parse.root().text_range().start() != 0 {
                continue;
            }
            let before = file.text();
            let edit = (*previous.get_or_insert_with(|| SourceEdit::between(before, text)))?;
            let Some(item) = edit.resize(data.item_range) else {
                continue;
            };
            let old = Fn::cast(file.parse.tree().node(data.node))?;
            let Some(block) = edit.resize(old.body()?.syntax().text_range()) else {
                continue;
            };
            // An external module can load the same physical file more than
            // once. The edited text must belong to just one collected body.
            if functions.iter().copied().any(|other| {
                other != id
                    && edit
                        .resize(self.hir.items.functions[other].item_range)
                        .is_some()
            }) {
                return None;
            }
            if self
                .arguments
                .get(&id)
                .is_some_and(|args| args.iter().any(|arg| arg.edit(text, edit).is_some()))
            {
                return Some(Region::Verified(id));
            }
            if !ordinary_syntax(old) {
                continue;
            }
            if !edit.preserves_other_positions(before, text, item.end() as usize) {
                let current_crate = &self.hir.items.crates[self.hir.items.main_crate().0 as usize];
                let latest = self
                    .const_positions
                    .get(&data.loc.file)
                    .copied()
                    .max(current_crate.last_observed_source_position(data.loc.file));
                if latest.is_some_and(|offset| offset as usize >= edit.start) {
                    return None;
                }
            }
            return Some(Region::Body(id, item, block, file.edition));
        }
        None
    }
}

/// Replaces one interval bounded by identical source on both sides.
#[derive(Clone, Copy)]
pub(super) struct SourceEdit {
    pub(super) start: usize,
    before_end: usize,
    after_end: usize,
}

impl SourceEdit {
    pub(super) fn between(before: &str, after: &str) -> Option<Self> {
        let prefix = before
            .bytes()
            .zip(after.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        if prefix == before.len() && prefix == after.len() {
            return None;
        }
        let start = before.floor_char_boundary(prefix);
        let suffix = before.as_bytes()[start..]
            .iter()
            .rev()
            .zip(after.as_bytes()[start..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let before_end = before.ceil_char_boundary(before.len() - suffix);
        let after_end = after.len() - (before.len() - before_end);
        Some(Self {
            start,
            before_end,
            after_end,
        })
    }

    pub(super) fn resize(self, containing: TextRange) -> Option<TextRange> {
        if self.start < containing.start() as usize || self.before_end > containing.end() as usize {
            return None;
        }
        let end = (containing.end() as usize - self.before_end).checked_add(self.after_end)?;
        Some(TextRange::new(containing.start(), u32::try_from(end).ok()?))
    }

    pub(super) fn inside_new(self, containing: TextRange) -> bool {
        self.start >= containing.start() as usize && self.after_end <= containing.end() as usize
    }

    /// Maps a span copied from the prefix or suffix of the previous source.
    pub(super) fn relocate(self, range: TextRange) -> Option<TextRange> {
        if range.end() as usize <= self.start {
            return Some(range);
        }
        let shift = |offset| {
            let distance = (offset as usize).checked_sub(self.before_end)?;
            u32::try_from(self.after_end.checked_add(distance)?).ok()
        };
        Some(TextRange::new(shift(range.start())?, shift(range.end())?))
    }

    fn preserves_other_positions(self, before: &str, after: &str, item_end: usize) -> bool {
        let before = &before[self.start..self.before_end];
        let changed = &after[self.start..self.after_end];
        before.matches('\n').count() == changed.matches('\n').count()
            && (before.rsplit('\n').next().unwrap_or("").chars().count()
                == changed.rsplit('\n').next().unwrap_or("").chars().count()
                || after[item_end..]
                    .split('\n')
                    .next()
                    .is_some_and(|line| line.trim().is_empty()))
    }
}

/// Changing neither offsets nor line breaks preserves the coordinates used
/// by the rest of the crate, including source-location macros.
pub(super) fn change_range(before: &str, after: &str) -> Option<(usize, usize)> {
    let before = before.as_bytes();
    let after = after.as_bytes();
    if before.len() != after.len() {
        return None;
    }
    let from = before.iter().zip(after).position(|(a, b)| a != b)?;
    let to = before.len()
        - before
            .iter()
            .rev()
            .zip(after.iter().rev())
            .position(|(a, b)| a != b)?;
    before[from..to]
        .iter()
        .zip(&after[from..to])
        .all(|(&a, &b)| a == b || (!matches!(a, b'\r' | b'\n') && !matches!(b, b'\r' | b'\n')))
        .then_some((from, to))
}

pub(super) fn ordinary_syntax(function: Fn<'_>) -> bool {
    function_syntax(function, false)
}

pub(super) fn function_syntax(function: Fn<'_>, added: bool) -> bool {
    use SyntaxKind::*;
    // These constructs can create declaration IDs, cross-body inputs or
    // expansion side effects while the crate collects its items.
    !function
        .syntax()
        .descendants()
        .skip(1)
        .any(|node| match node.kind() {
            ATTR => {
                !added
                    || node.parent() != Some(function.syntax())
                    || Attr::cast(node)
                        .and_then(|attr| attr.meta()?.path())
                        .is_none_or(|path| path.syntax().text() != "allow")
            }
            ARRAY_EXPR | ARRAY_TYPE | CONST_ARG => !added,
            MACRO_CALL | MACRO_EXPR | MACRO_PAT | MACRO_TYPE | FN | STRUCT | ENUM | UNION
            | IMPL | TRAIT | TYPE_ALIAS | CONST | STATIC | MODULE | USE | EXTERN_CRATE
            | EXTERN_BLOCK => true,
            _ => false,
        })
        && !function.syntax().tokens().any(|token| {
            matches!(token.kind(), CONST_KW | ASYNC_KW | MACRO_KW)
                || matches!(token.lexical_kind(), IDENT | LIFETIME_IDENT)
                    && !token.text().is_ascii()
        })
}
