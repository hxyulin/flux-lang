//! Measures an isolated body edit against a retained source and type context.
//! This probe uses a single file and excludes edits that can add item records.

use flux_hir::{Diagnostic, FunctionId, Hir};
use flux_syntax::ast::{AstNode, Fn};
use flux_syntax::{SyntaxKind, TextRange};
use flux_ty::TypedFile;
use std::collections::HashSet;
use std::fmt::Write;
use std::time::{Duration, Instant};

type Diagnostics = Vec<(TextRange, String)>;

fn diagnostics(iter: impl IntoIterator<Item = Diagnostic>) -> Diagnostics {
    iter.into_iter().map(|d| (d.range, d.message)).collect()
}

fn fixture(functions: u32) -> String {
    let mut source = String::from("fn helper(num: u32) -> u32 { num + 1 }\n");
    for index in 0..functions {
        writeln!(
            &mut source,
            "fn f{index}(n: u32) -> u32 {{ helper(n) + {index} }}"
        )
        .unwrap();
    }
    source.push_str("fn edited(input: &mut u32) -> u32 ");
    source.push_str(&body("{ helper(*input) }"));
    source.push('\n');
    source
}

fn body(text: &str) -> String {
    format!("{{{:<80}}}", &text[1..text.len() - 1])
}

fn baseline(source: &str) -> (Hir, TypedFile, FunctionId) {
    let (db, _, hir) = flux_hir::lower_text("body_edit_probe.rs", source);
    assert!(db.syntax_errors().is_empty());
    assert!(hir.diagnostics.is_empty());
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty());
    assert!(flux_mir::build_file(&hir, &typed).diagnostics.is_empty());
    let function = hir
        .bodies
        .iter()
        .map(|(id, _)| id)
        .find(|&id| hir.items.functions[id].name.as_str() == "edited")
        .unwrap();
    (hir, typed, function)
}

fn fresh(source: &str) -> Diagnostics {
    let (db, _, hir) = flux_hir::lower_text("body_edit_probe.rs", source);
    check(db, hir)
}

fn check(db: flux_hir::SourceDb, hir: Hir) -> Diagnostics {
    let errors = db.syntax_errors();
    if !errors.is_empty() {
        return diagnostics(errors);
    }
    if !hir.diagnostics.is_empty() {
        return diagnostics(hir.diagnostics);
    }
    let typed = flux_mir::check_file(&hir);
    if !typed.diagnostics.is_empty() {
        return diagnostics(typed.diagnostics);
    }
    diagnostics(flux_mir::build_file(&hir, &typed).diagnostics)
}

fn recheck(
    original: &str,
    edited: &str,
    hir: &mut Hir,
    typed: &mut TypedFile,
    id: FunctionId,
) -> Option<Diagnostics> {
    let function = &hir.items.functions[id];
    let (body, map) = hir.body(id)?;
    let body_range = map.exprs[body.root];
    let start = body_range.start() as usize;
    let end = body_range.end() as usize;
    // Equal byte widths preserve the rest of the file's source coordinates.
    if original.len() != edited.len()
        || original.as_bytes()[..start] != edited.as_bytes()[..start]
        || original.as_bytes()[end..] != edited.as_bytes()[end..]
    {
        return None;
    }
    let range = function.item_range;
    let previous_node = function.node;
    let parse =
        flux_syntax::parse_source_file(edited.get(range.start() as usize..range.end() as usize)?)
            .with_source_offset(range.start());
    if !parse.errors().is_empty() || parse.root().children().take(2).count() != 1 {
        return None;
    }
    let new_fn = Fn::cast(parse.root().children().next()?)?;
    let block = new_fn.body()?.syntax();
    if block.text_range() != body_range
        || block.descendants().any(|node| {
            use SyntaxKind::*;
            matches!(
                node.kind(),
                ATTR | MACRO_CALL
                    | FN
                    | STRUCT
                    | ENUM
                    | UNION
                    | IMPL
                    | TRAIT
                    | TYPE_ALIAS
                    | CONST
                    | STATIC
                    | MODULE
                    | USE
                    | EXTERN_CRATE
                    | EXTERN_BLOCK
                    | ARRAY_EXPR
                    | ARRAY_TYPE
                    | CONST_ARG
                    | CLOSURE_EXPR
            )
        })
        || block
            .tokens()
            .any(|token| matches!(token.kind(), SyntaxKind::CONST_KW | SyntaxKind::ASYNC_KW))
    {
        return None;
    }
    hir.items.functions[id].node = new_fn.syntax().id();
    let lowered = flux_hir::lower_body(parse.tree(), &hir.items, id);
    hir.items.functions[id].node = previous_node;
    if !lowered.diagnostics.is_empty() {
        return Some(diagnostics(lowered.diagnostics));
    }
    let result = flux_ty::infer_body(
        &hir.items,
        &typed.sigs,
        id,
        &lowered.body,
        &lowered.source_map,
    );
    if !result.diagnostics.is_empty() {
        return Some(diagnostics(result.diagnostics));
    }
    if !result.missing_lens.is_empty()
        || !result.new_arg_tys.is_empty()
        || !result.opaques.is_empty()
        || !result.deferred_auto_traits.is_empty()
    {
        return None;
    }
    let old_body = hir
        .bodies
        .insert(id, (lowered.body, lowered.source_map))
        .unwrap();
    let old_types = typed
        .bodies
        .insert(id, std::sync::Arc::new(result))
        .unwrap();
    let mir = flux_mir::build(hir, typed, id);
    hir.bodies.insert(id, old_body);
    typed.bodies.insert(id, old_types);
    if !mir.promoted.is_empty() || !mir.inline_constants.is_empty() || !mir.bugs.is_empty() {
        return None;
    }
    let (borrows, _) = flux_mir::borrowck::check(
        &mir,
        &hir.items,
        &typed.sigs,
        &flux_mir::borrowck::Requirements::default(),
    );
    Some(diagnostics(mir.init_errors.into_iter().chain(borrows)))
}

fn check_new_function(
    original: &str,
    edited: &str,
    old_names: &HashSet<&str>,
) -> Option<Diagnostics> {
    let added = edited.strip_prefix(original)?;
    let parse = flux_syntax::parse_source_file(added);
    let mut items = parse.root().children();
    let function = Fn::cast(items.next()?)?;
    if !parse.errors().is_empty() || items.next().is_some() {
        return None;
    }
    let name = &added[function.name()?.syntax().text_range()];
    let body = function.body()?.syntax();
    // A private, closed scalar function cannot change an old binding unless
    // its name was already read. The probe records every old identifier as
    // a conservative read and falls back for richer signatures or bodies.
    if old_names.contains(name)
        || added[..body.text_range().start() as usize] != format!("fn {name}() -> u32 ")
        || body.tokens().any(|token| {
            use SyntaxKind::*;
            !matches!(
                token.kind(),
                WHITESPACE | L_CURLY | R_CURLY | INT_NUMBER | TRUE_KW | FALSE_KW | PLUS
            )
        })
    {
        return None;
    }
    let offset = original.len() as u32;
    let (db, _, hir) = flux_hir::lower_text_bare("new_function.rs", added);
    Some(
        check(db, hir)
            .into_iter()
            .map(|(range, message)| {
                (
                    TextRange::new(offset + range.start(), offset + range.end()),
                    message,
                )
            })
            .collect(),
    )
}

#[test]
#[ignore = "manual compiler experiment with a cold oracle for each edit"]
fn retained_declarations() {
    let original = fixture(768);
    let (mut hir, mut typed, function) = baseline(&original);
    let original_body = body("{ helper(*input) }");
    let mut fast = Vec::<Duration>::new();
    let mut cold = Vec::<Duration>::new();
    for replacement in [
        "{ helper(*input) + 2 }",
        "{ helper(true) }",
        "{ let borrowed = &*input; *input = 1; *borrowed }",
    ] {
        let edited = original.replace(&original_body, &body(replacement));
        for _ in 0..7 {
            let start = Instant::now();
            let actual = recheck(&original, &edited, &mut hir, &mut typed, function)
                .expect("ordinary body edit");
            fast.push(start.elapsed());
            let start = Instant::now();
            let expected = fresh(&edited);
            cold.push(start.elapsed());
            assert_eq!(actual, expected, "{replacement}");
        }
    }
    let inserted = format!("{original}fn new_function() {{}}\n");
    assert!(recheck(&original, &inserted, &mut hir, &mut typed, function).is_none());
    let changed_signature = original.replacen("helper(num: u32)", "helper(num: bool)", 1);
    assert!(
        recheck(
            &original,
            &changed_signature,
            &mut hir,
            &mut typed,
            function
        )
        .is_none()
    );
    fast.sort_unstable();
    cold.sort_unstable();
    println!(
        "{} edits, median body-only {:?}, median cold {:?}",
        fast.len(),
        fast[fast.len() / 2],
        cold[cold.len() / 2]
    );

    let parse = flux_syntax::parse_source_file(&original);
    let names = parse
        .root()
        .tokens()
        .filter(|token| token.kind() == SyntaxKind::IDENT)
        .map(|token| token.text())
        .collect::<HashSet<_>>();
    let mut insert_fast = Vec::new();
    let mut insert_cold = Vec::new();
    for function in [
        "fn new_function() -> u32 { 41 + 1 }\n",
        "fn new_function() -> u32 { false }\n",
    ] {
        let edited = format!("{original}{function}");
        for _ in 0..7 {
            let start = Instant::now();
            let actual =
                check_new_function(&original, &edited, &names).expect("new closed function");
            insert_fast.push(start.elapsed());
            let start = Instant::now();
            let expected = fresh(&edited);
            insert_cold.push(start.elapsed());
            assert_eq!(actual, expected);
        }
    }
    let conflicts = format!("{original}fn helper() -> u32 {{ 1 }}\n");
    let nonlocal = format!("{original}fn new_function() -> u32 {{ helper(1) }}\n");
    assert!(check_new_function(&original, &conflicts, &names).is_none());
    assert!(check_new_function(&original, &nonlocal, &names).is_none());
    insert_fast.sort_unstable();
    insert_cold.sort_unstable();
    println!(
        "{} additions, median one new function {:?}, median cold {:?}",
        insert_fast.len(),
        insert_fast[insert_fast.len() / 2],
        insert_cold[insert_cold.len() / 2],
    );
}
