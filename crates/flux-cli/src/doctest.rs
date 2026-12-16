//! Markdown examples compiled with the package's real source dependency graph.
use crate::build::SourceInput;
use flux_syntax::ast::AstNode;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use std::path::Path;
use std::process::{Command, ExitCode};

#[derive(Default, Debug)]
struct Example {
    code: String,
    ignore: bool,
    no_run: bool,
    compile_fail: bool,
    should_panic: bool,
    test_harness: bool,
    line: usize,
    edition: Option<flux_syntax::Edition>,
}

/// The examples rustdoc would run: every fenced or indented Rust code block.
fn markdown(docs: &str) -> Vec<Example> {
    let mut examples = Vec::new();
    let mut events = Parser::new(docs).into_offset_iter();
    while let Some((event, range)) = events.next() {
        let Event::Start(Tag::CodeBlock(kind)) = event else {
            continue;
        };
        let info = match &kind {
            CodeBlockKind::Fenced(info) => info,
            CodeBlockKind::Indented => "",
        };
        let Some(mut example) = Example::new(info) else {
            continue;
        };
        example.line = docs[..range.start].matches('\n').count() + 1;
        let mut text = String::new();
        while let Some((Event::Text(part), _)) = events.next() {
            text.push_str(&part);
        }
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("##") {
                example.code.push_str(&line.replacen("##", "#", 1));
            } else if trimmed != "#" {
                example
                    .code
                    .push_str(trimmed.strip_prefix("# ").unwrap_or(line));
            }
            example.code.push('\n');
        }
        examples.push(example);
    }
    examples
}

impl Example {
    /// Reads a code block's info string. Returns `None` for other languages.
    fn new(info: &str) -> Option<Self> {
        let mut example = Self::default();
        // A Rust flag counts only before the first tag of another language.
        let (mut rust, mut other, mut custom) = (false, false, false);
        for flag in info.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
            match flag {
                "rust" => rust = true,
                "custom" => custom = true,
                "should_panic" => example.should_panic = true,
                "no_run" => example.no_run = true,
                "compile_fail" => example.compile_fail = true,
                "test_harness" => example.test_harness = true,
                // Each example is already a crate of its own.
                "standalone" | "standalone_crate" => {}
                "ignore" => example.ignore = true,
                _ => {
                    if let Some(target) = flag.strip_prefix("ignore-") {
                        example.ignore |= std::env::consts::OS.contains(target)
                            || std::env::consts::ARCH.contains(target);
                    } else if let Some(edition) = flag.strip_prefix("edition") {
                        example.edition = crate::cargo::edition(edition).ok();
                        continue;
                    } else {
                        // `{.class}` only styles the block.
                        other |= !flag.starts_with('{');
                        continue;
                    }
                }
            }
            rust |= !other;
        }
        (!custom && (rust || !other)).then_some(example)
    }
}

pub(crate) fn run(
    sources: &[SourceInput],
    root: usize,
    dependencies: &[(String, usize)],
    output: &Path,
    options: crate::BuildOptions,
    jobs: usize,
    native: &flux_codegen::NativeLink,
) -> Result<ExitCode, String> {
    // A staged suite forbids the library sources in this process. The crates
    // then go on top of the suite, as in a build.
    crate::builtins::activate_selected()?;
    let suite = crate::builtins::active();
    let mut db = suite.map_or_else(flux_hir::SourceDb::new, |suite| suite.db.fork());
    db.set_panic_strategy(options.panic_strategy);
    db.set_debug_assertions(options.debug_assertions());
    let mut graph = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let file = if let Some(macros) = &source.host_macros {
            db.add_proc_macro_crate(source.file.clone(), macros.clone())
        } else {
            db.load_with_edition(&source.file, source.edition)?
        };
        let mut cfg = source.cfg.clone();
        if index == root {
            cfg.names.push(flux_intern::Symbol::intern("doctest"));
        }
        db.set_crate_cfg(file, cfg)?;
        if let Some(env) = &source.environment {
            db.set_crate_env(file, env.clone())?;
            db.inherit_env(super::cargo::inherited_environment().clone());
        }
        graph.push(flux_hir::SourceCrate {
            root: file,
            name: flux_intern::Symbol::intern(&source.name),
            dependencies: source
                .dependencies
                .iter()
                .map(|(name, id)| (flux_intern::Symbol::intern(name), *id))
                .collect(),
        });
    }
    let hir = match suite {
        Some(suite) => flux_hir::lower_sources_on(&mut db, (*suite.items).clone(), &graph),
        None => flux_hir::lower_sources(&mut db, &graph),
    };
    let krate = hir
        .items
        .crates
        .iter()
        .enumerate()
        .find_map(|(index, data)| {
            (hir.items.modules[data.root].file == graph[root].root)
                .then_some(flux_hir::CrateId(index as u32))
        })
        .ok_or("missing documentation crate")?;
    let docs = flux_hir::documentation(&hir.items, krate)?;
    let directory = output
        .parent()
        .ok_or("doctest output has no parent")?
        .join("doctests");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let mut passed = 0;
    let mut failed = 0;
    let mut ignored = 0;
    let mut index = 0;
    for doc in docs {
        for example in markdown(&doc.markdown) {
            index += 1;
            let label = format!(
                "{} - example {}",
                doc.path.display(),
                doc.line + example.line - 1
            );
            if example.ignore {
                ignored += 1;
                println!("test {label} ... ignored");
                continue;
            }
            let path = directory.join(format!("example-{index}.rs"));
            let binary = directory.join(format!("example-{index}"));
            let parse = flux_syntax::parse_source_file(&example.code);
            let has_main=flux_syntax::ast::SourceFile::cast(parse.tree().root()).is_some_and(|s|s.items().any(|i|matches!(i,flux_syntax::ast::Item::Fn(f) if f.name().is_some_and(|n|n.text()=="main"))));
            let code = if has_main || example.test_harness {
                example.code
            } else {
                let root_node =
                    flux_syntax::ast::SourceFile::cast(parse.tree().root()).expect("source root");
                let mut body = example.code.clone();
                let mut header = String::new();
                let attrs: Vec<_> = root_node.attrs().collect();
                for attr in attrs.iter().rev() {
                    let range = attr.syntax().text_range();
                    let text = attr.syntax().text();
                    header = format!("{text}\n{header}");
                    body.replace_range(range.start() as usize..range.end() as usize, "");
                }
                if body.trim_end().ends_with("(())") {
                    format!(
                        "{header}fn main() {{ fn inner() -> core::result::Result<(), impl core::fmt::Debug> {{\n{body}\n}} inner().unwrap() }}\n"
                    )
                } else {
                    format!("{header}fn main() {{\n{body}\n}}\n")
                }
            };
            std::fs::write(&path, code).map_err(|e| e.to_string())?;
            let mut graph = sources.to_vec();
            let mut input = SourceInput::standalone(&path, "doctest");
            input.edition = example.edition.unwrap_or(sources[root].edition);
            input.cfg = sources[root].cfg.clone();
            if example.test_harness {
                input.cfg.names.extend([
                    flux_intern::Symbol::intern("test"),
                    flux_intern::Symbol::intern("__flux_test_harness"),
                ]);
            }
            input.environment = sources[root].environment.clone();
            input.compilation_dir = sources[root].compilation_dir.clone();
            input.dependencies = dependencies.to_vec();
            graph.push(input);
            let status = super::cargo::native::build::run(
                &graph,
                graph.len() - 1,
                &binary,
                options,
                jobs,
                false,
                native,
            );
            let compiled = matches!(&status,Ok(code) if *code==ExitCode::SUCCESS);
            let okay = if example.compile_fail {
                matches!(&status,Ok(code) if *code!=ExitCode::SUCCESS)
            } else if !compiled {
                false
            } else if example.no_run {
                true
            } else {
                let directory = sources[root]
                    .environment
                    .as_ref()
                    .and_then(|env| env.get("CARGO_MANIFEST_DIR"))
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| {
                        sources[root]
                            .file
                            .parent()
                            .unwrap_or(Path::new("."))
                            .to_owned()
                    });
                let status = Command::new(&binary)
                    .current_dir(directory)
                    .status()
                    .map_err(|e| e.to_string())?;
                if example.should_panic {
                    status.code() == Some(101)
                } else {
                    status.success()
                }
            };
            if let Err(error) = status {
                eprintln!("{error}");
            }
            if okay {
                passed += 1;
                println!("test {label} ... ok");
            } else {
                failed += 1;
                println!("test {label} ... FAILED");
            }
        }
    }
    println!("doctest result: {passed} passed; {failed} failed; {ignored} ignored");
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(101)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fences_hidden_lines_and_languages() {
        let cases = markdown(
            "```python\nnot rust\n```\n```rust,no_run\n# let x=1;\n##[allow(unused)]\nassert_eq!(x,1);\n```\n```compile_fail,E9999\nbad();\n```\n",
        );
        assert_eq!(cases.len(), 2);
        assert!(cases[0].no_run);
        assert!(cases[0].code.contains("let x=1;"));
        assert!(cases[0].code.contains("#[allow(unused)]"));
        assert!(cases[1].compile_fail);
    }
}
