//! Rendering and reporting for compiler diagnostics and warnings.

use std::collections::HashSet;
use std::path::Path;

use flux_hir::{Diagnostic, SourceDb};
use flux_syntax::TextRange;

/// Warnings do not affect the compilation's success status.
pub fn report_warnings(db: &SourceDb, warnings: &[Diagnostic]) {
    eprint!("{}", render_warnings(db, warnings));
}

pub fn render_warnings(db: &SourceDb, warnings: &[Diagnostic]) -> String {
    let mut text = String::new();
    for warning in warnings {
        let mut warning = warning.clone();
        db.resolve_diagnostic(&mut warning);
        let file = db.file(warning.file);
        let (line, column) = line_column(file.text(), warning.range.start());
        text += &format!(
            "{}:{line}:{column}: warning: {}\n",
            file.path.display(),
            warning.message
        );
    }
    text
}

/// Reports `diagnostics` in order of file and position; returns whether there
/// were none.
pub fn report_all(db: &SourceDb, diagnostics: &mut [Diagnostic]) -> bool {
    report_remaining(db, diagnostics, &[]);
    diagnostics.is_empty()
}

/// Reports diagnostics while suppressing any that were already printed.
pub fn report_remaining(
    db: &SourceDb,
    diagnostics: &mut [Diagnostic],
    already_reported: &[Diagnostic],
) {
    for d in diagnostics.iter_mut() {
        db.resolve_diagnostic(d);
    }
    Diagnostic::sort(diagnostics);
    // Each expansion of a macro reports what is wrong in its definition
    // again, at the same place: once is enough.
    let mut seen: HashSet<_> = already_reported
        .iter()
        .map(|d| (d.file, d.range, &d.message))
        .collect();
    for d in diagnostics.iter() {
        if !seen.insert((d.file, d.range, &d.message)) {
            continue;
        }
        let f = db.file(d.file);
        report(&f.path, f.text(), d.range, &d.message);
    }
}

/// Prints `file:line:column: error: message`.
pub fn report(file: &Path, text: &str, range: TextRange, message: &str) {
    let (line, column) = line_column(text, range.start());
    eprintln!("{}:{line}:{column}: error: {message}", file.display());
}

/// One-based line and column (in characters) of `offset`.
fn line_column(text: &str, offset: u32) -> (usize, usize) {
    let before = &text[..offset as usize];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = before.matches('\n').count() + 1;
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}
