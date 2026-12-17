//! Builds isolated macro hosts with Flux's token API, using rustc as a bootstrap compiler.

mod cache;
mod session;
pub use cache::{Purity, forget_purity, record_purity};
pub(super) use session::{Catalog, SessionProtocol};

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use flux_hir::{ProcMacro, ProcMacroExpander, ProcMacroInput, ProcMacroKind, ProcMacroToken};
use flux_intern::Symbol;
use flux_proc_macro::{
    Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree,
};
use flux_syntax::Edition;
use flux_syntax::ast::{self, AstNode};
use flux_syntax::{SyntaxKind, T, TextRange, TokenOrigin};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;

/// Compiles a local macro crate and returns its exported macro descriptors.
pub fn build_host(
    source: &Path,
    crate_name: &str,
    edition: Edition,
    output: &Path,
    dependencies: &[(String, PathBuf)],
    search_paths: &[PathBuf],
    manifest_dir: &Path,
) -> Result<Vec<ProcMacro>, String> {
    std::fs::create_dir_all(output)
        .map_err(|e| format!("cannot create procedural macro host directory: {e}"))?;
    let output = output.canonicalize().map_err(|e| e.to_string())?;
    let source = source.canonicalize().map_err(|e| e.to_string())?;
    let edition_name = match edition {
        Edition::E2015 => "2015",
        Edition::E2018 => "2018",
        Edition::E2021 => "2021",
        Edition::E2024 => "2024",
    };

    // Let rustc enforce proc-macro crate/export rules before transforming the crate
    // into a host executable. Ordinary executable compilation cannot enforce them.
    let mut validate = rustc(edition_name, dependencies, search_paths);
    validate
        .current_dir(manifest_dir)
        .env("CARGO_MANIFEST_DIR", manifest_dir);
    validate
        .arg(&source)
        .args([
            "--crate-name",
            crate_name,
            "--crate-type",
            "proc-macro",
            "--extern",
            "proc_macro",
            "--emit",
            "metadata",
            "-o",
        ])
        .arg(output.join("validated.rmeta"));
    run(&mut validate, "validate procedural macro crate")?;
    let prepared = prepare_source(&source, edition, &output)?;
    let exports = prepared.exports;
    let transformed = prepared.text;
    let api = output.join("libflux_proc_macro.rlib");
    flux_proc_macro::write_sources(&output).map_err(|e| e.to_string())?;
    let runtime = output.join("lib.rs");
    let mut compile_api = Command::new("rustc");
    compile_api
        .arg(runtime)
        .args([
            "--edition=2024",
            "--crate-name",
            "proc_macro",
            "--crate-type",
            "rlib",
            "-o",
        ])
        .arg(&api);
    run(&mut compile_api, "build procedural macro token API")?;

    let mut arms = String::new();
    for export in &exports {
        let function = export.function.as_str();
        let invocation = if export.kind == ProcMacroKind::Attribute {
            format!("crate::{function}(attribute,input)")
        } else {
            format!("crate::{function}(input)")
        };
        arms.push_str(&format!("{:?} => {invocation},\n", export.name));
    }
    let runner = format!(
        r#"
{transformed}
extern crate proc_macro as __flux_proc_macro;
fn main() {{
    let result = ::std::panic::catch_unwind(|| {{
        __flux_proc_macro::__flux_serve(|name, attribute, input| {{
            let _ = (&attribute, &input);
            let output = match name {{
                {arms}
                _=>return ::std::result::Result::Err("unknown procedural macro".into()),
            }};
            ::std::result::Result::Ok(output)
        }})
    }});
    match result {{
        ::std::result::Result::Ok(::std::result::Result::Ok(())) => {{}},
        ::std::result::Result::Ok(::std::result::Result::Err(e)) => {{
            ::std::eprintln!("{{e}}");
            ::std::process::exit(1);
        }},
        ::std::result::Result::Err(_) => ::std::process::exit(1),
    }}
}}
"#
    );
    let runner_path = prepared.path;
    std::fs::write(&runner_path, runner).map_err(|e| e.to_string())?;
    let executable = output.join("host");
    let mut compile = rustc(edition_name, dependencies, search_paths);
    compile
        .current_dir(manifest_dir)
        .env("CARGO_MANIFEST_DIR", manifest_dir);
    compile
        .arg(runner_path)
        .arg("--remap-path-prefix")
        .arg(format!("{}=/", prepared.mirror.display()))
        .args([
            "--cfg",
            "proc_macro",
            "-Aexplicit_builtin_cfgs_in_flags",
            "--crate-name",
            crate_name,
            "--extern",
        ])
        .arg(format!("proc_macro={}", api.display()))
        .arg("-o")
        .arg(&executable);
    run(&mut compile, "build procedural macro host")?;
    Ok(descriptors(&executable, exports))
}

fn rustc(edition: &str, dependencies: &[(String, PathBuf)], search_paths: &[PathBuf]) -> Command {
    let mut cmd = Command::new("rustc");
    cmd.arg(format!("--edition={edition}"));
    for (name, path) in dependencies {
        cmd.arg("--extern")
            .arg(format!("{name}={}", path.display()));
    }
    for path in search_paths {
        cmd.arg("-L").arg(format!("dependency={}", path.display()));
    }
    cmd
}
fn run(command: &mut Command, action: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|e| format!("cannot {action}: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "cannot {action}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "ProcMacroKind")]
enum ExportKind {
    Derive,
    Attribute,
    Function,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Export {
    pub name: String,
    pub function: String,
    #[serde(with = "ExportKind")]
    pub kind: ProcMacroKind,
    pub helpers: Vec<String>,
}

pub struct PreparedSource {
    pub text: String,
    pub exports: Vec<Export>,
    pub path: PathBuf,
    pub mirror: PathBuf,
}

/// Prepares an output-owned source mirror so rustc retains source-relative loading.
pub fn prepare_source(
    source: &Path,
    edition: Edition,
    output: &Path,
) -> Result<PreparedSource, String> {
    prepare_source_with_cfg(source, edition, output, &host_cfg()?)
}

fn prepare_source_with_cfg(
    source: &Path,
    edition: Edition,
    output: &Path,
    cfg: &HashSet<String>,
) -> Result<PreparedSource, String> {
    let text = std::fs::read_to_string(source)
        .map_err(|e| format!("cannot read procedural macro source: {e}"))?;
    let (text, exports) = transform(&text, edition, cfg)?;
    let mirror = output.join("sources");
    let parent = source
        .parent()
        .ok_or("expected procedural macro source directory")?;
    let path = mirror.join(
        source
            .strip_prefix(Path::new("/"))
            .map_err(|_| "expected absolute macro source path")?,
    );
    // Only the path to the generated root consists of real directories. Each
    // sibling is a link into the original tree. No source directory is changed.
    let mut original = PathBuf::from("/");
    let mut destination = mirror.clone();
    std::fs::create_dir_all(&destination).map_err(|e| e.to_string())?;
    let components: Vec<_> = parent
        .strip_prefix("/")
        .map_err(|_| "expected absolute macro source path")?
        .components()
        .collect();
    for next in components.iter().map(Some).chain(std::iter::once(None)) {
        let next_name = next.map(|component| component.as_os_str());
        for entry in std::fs::read_dir(&original)
            .map_err(|e| format!("cannot mirror macro source directory: {e}"))?
        {
            let entry = entry.map_err(|e| e.to_string())?;
            if next_name == Some(entry.file_name().as_os_str())
                || (next.is_none() && entry.path() == source)
            {
                continue;
            }
            let link = destination.join(entry.file_name());
            if std::fs::symlink_metadata(&link).is_ok() {
                continue;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(entry.path(), &link)
                .map_err(|e| format!("cannot link macro source: {e}"))?;
            #[cfg(not(unix))]
            return Err(
                "procedural macro source mirrors are not supported on this host yet".into(),
            );
        }
        if let Some(component) = next {
            original.push(component.as_os_str());
            destination.push(component.as_os_str());
            std::fs::create_dir_all(&destination).map_err(|e| e.to_string())?;
        }
    }
    Ok(PreparedSource {
        text,
        exports,
        path,
        mirror,
    })
}

fn host_cfg() -> Result<HashSet<String>, String> {
    let output = Command::new("rustc")
        .args(["--print", "cfg", "--crate-type", "proc-macro"])
        .output()
        .map_err(|e| format!("cannot read macro host configuration: {e}"))?;
    if !output.status.success() {
        return Err("cannot read macro host configuration".into());
    }
    let mut cfg: HashSet<_> = String::from_utf8(output.stdout)
        .map_err(|e| e.to_string())?
        .lines()
        .map(str::to_owned)
        .collect();
    cfg.insert("proc_macro".into());
    Ok(cfg)
}

fn predicate(tokens: &[TokenTree], cfg: &HashSet<String>) -> Result<bool, String> {
    let tokens = if matches!(tokens.last(), Some(TokenTree::Punct(p)) if p.as_char() == ',') {
        &tokens[..tokens.len() - 1]
    } else {
        tokens
    };
    match tokens {
        [TokenTree::Ident(name)] => Ok(cfg.contains(&name.to_string())),
        [
            TokenTree::Ident(name),
            TokenTree::Punct(equal),
            TokenTree::Literal(value),
        ] if equal.as_char() == '=' => {
            let value = value.to_string();
            let decoded = if let Some(raw) = value.strip_prefix('r') {
                let hashes = raw.bytes().take_while(|&byte| byte == b'#').count();
                raw.get(hashes + 1..raw.len().saturating_sub(hashes + 1))
                    .ok_or("invalid cfg string")?
                    .to_owned()
            } else {
                serde_json::from_str::<String>(&value)
                    .map_err(|_| "unsupported cfg string literal")?
            };
            Ok(cfg.contains(&format!(
                "{name}={}",
                serde_json::to_string(&decoded).map_err(|e| e.to_string())?
            )))
        }
        [TokenTree::Ident(name), TokenTree::Group(group)]
            if group.delimiter() == Delimiter::Parenthesis =>
        {
            let values = group.stream().into_iter().collect::<Vec<_>>();
            let mut arguments: Vec<_> = values
                .split(|token| matches!(token, TokenTree::Punct(p) if p.as_char() == ','))
                .collect();
            if arguments.last().is_some_and(|part| part.is_empty()) {
                arguments.pop();
            }
            if arguments.iter().any(|part| part.is_empty()) {
                return Err("expected a cfg predicate".into());
            }
            let values = arguments
                .iter()
                .map(|part| predicate(part, cfg))
                .collect::<Result<Vec<_>, _>>()?;
            match name.to_string().as_str() {
                "all" => Ok(values.into_iter().all(|value| value)),
                "any" => Ok(values.into_iter().any(|value| value)),
                "not" => match values.as_slice() {
                    [value] => Ok(!value),
                    _ => Err("expected one cfg predicate".into()),
                },
                _ => Err("unsupported cfg predicate".into()),
            }
        }
        _ => Err("unsupported cfg predicate".into()),
    }
}

fn attribute_tokens(attr: ast::Attr<'_>) -> Result<Vec<TokenTree>, String> {
    let stream: TokenStream = attr
        .syntax()
        .text()
        .parse()
        .map_err(|_| "invalid procedural macro attribute")?;
    let mut tokens = stream.into_iter();
    tokens.next();
    let Some(TokenTree::Group(group)) = tokens.next() else {
        return Err("expected attribute tokens".into());
    };
    Ok(group.stream().into_iter().collect())
}

fn expand_attribute(
    tokens: Vec<TokenTree>,
    cfg: &HashSet<String>,
    output: &mut Vec<Vec<TokenTree>>,
    depth: usize,
) -> Result<(), String> {
    if depth > 128 {
        return Err("recursion limit reached in conditional macro attributes".into());
    }
    if matches!(tokens.first(), Some(TokenTree::Ident(name)) if name == "cfg_attr") {
        let [_, TokenTree::Group(arguments)] = tokens.as_slice() else {
            return Err("expected cfg_attr arguments".into());
        };
        let arguments: Vec<_> = arguments.stream().into_iter().collect();
        let mut parts =
            arguments.split(|token| matches!(token, TokenTree::Punct(p) if p.as_char() == ','));
        if predicate(parts.next().ok_or("expected cfg_attr predicate")?, cfg)? {
            for part in parts.filter(|part| !part.is_empty()) {
                expand_attribute(part.to_vec(), cfg, output, depth + 1)?;
            }
        }
    } else {
        output.push(tokens);
    }
    Ok(())
}

fn transform(
    text: &str,
    edition: Edition,
    cfg: &HashSet<String>,
) -> Result<(String, Vec<Export>), String> {
    let parse = flux_syntax::parse_source_text_with_edition(text.into(), edition);
    if !parse.errors().is_empty() {
        return Err("procedural macro source uses syntax not supported yet".into());
    }
    let tree = parse.tree();
    let root = tree.root();
    let mut edits = Vec::new();
    let mut exports = Vec::new();
    for node in root.children() {
        let Some(function) = ast::Fn::cast(node) else {
            continue;
        };
        let mut attributes = Vec::new();
        for attr in function.attrs() {
            let mut expanded = Vec::new();
            expand_attribute(attribute_tokens(attr)?, cfg, &mut expanded, 0)?;
            attributes.push((attr, expanded));
        }
        let enabled = attributes
            .iter()
            .flat_map(|(_, expanded)| expanded)
            .try_fold(true, |enabled, tokens| -> Result<bool, String> {
                if matches!(tokens.first(), Some(TokenTree::Ident(name)) if name == "cfg") {
                    let [_, TokenTree::Group(group)] = tokens.as_slice() else {
                        return Err("expected cfg predicate".into());
                    };
                    Ok(enabled && predicate(&group.stream().into_iter().collect::<Vec<_>>(), cfg)?)
                } else {
                    Ok(enabled)
                }
            })?;
        if !enabled {
            continue;
        }
        if function.name().is_some_and(|name| name.text() == "main") {
            return Err("a main function in procedural macro crates is not supported yet".into());
        }
        for (attr, expanded) in attributes {
            let mut retained = Vec::new();
            for tokens in expanded {
                if let Some(export) = macro_export(function, &tokens)? {
                    exports.push(export);
                } else {
                    retained.push(tokens);
                }
            }
            let mut replacement = retained
                .into_iter()
                .map(|tokens| format!("#[{}]", tokens.into_iter().collect::<TokenStream>()))
                .collect::<String>();
            replacement.push_str(
                &"\n".repeat(
                    attr.syntax()
                        .text()
                        .bytes()
                        .filter(|&byte| byte == b'\n')
                        .count(),
                ),
            );
            let range = attr.syntax().text_range();
            edits.push((range.start() as usize, range.end() as usize, replacement));
        }
    }
    edits.sort_by_key(|(start, _, _)| *start);
    let mut transformed = text.to_owned();
    for (start, end, replacement) in edits.into_iter().rev() {
        transformed.replace_range(start..end, &replacement);
    }
    Ok((transformed, exports))
}

pub fn function_exports(
    function: ast::Fn<'_>,
    cfg: &HashSet<String>,
) -> Result<Vec<Export>, String> {
    let mut attributes = Vec::new();
    for attr in function.attrs() {
        expand_attribute(attribute_tokens(attr)?, cfg, &mut attributes, 0)?;
    }
    let mut exports = Vec::new();
    for tokens in attributes {
        if let Some(export) = macro_export(function, &tokens)? {
            exports.push(export);
        }
    }
    Ok(exports)
}

fn macro_export(function: ast::Fn<'_>, tokens: &[TokenTree]) -> Result<Option<Export>, String> {
    let Some(TokenTree::Ident(name)) = tokens.first() else {
        return Ok(None);
    };
    let kind = match name.to_string().as_str() {
        "proc_macro" => ProcMacroKind::Function,
        "proc_macro_attribute" => ProcMacroKind::Attribute,
        "proc_macro_derive" => ProcMacroKind::Derive,
        _ => return Ok(None),
    };
    if kind != ProcMacroKind::Derive && tokens.len() != 1 {
        return Err("procedural macro entry attributes do not accept arguments".into());
    }
    let function = function
        .name()
        .ok_or("expected a procedural macro function name")?
        .text()
        .to_owned();
    let (name, helpers) = if kind == ProcMacroKind::Derive {
        if tokens.len() != 2 {
            return Err("expected derive arguments".into());
        }
        let Some(TokenTree::Group(args)) = tokens.get(1) else {
            return Err("expected derive arguments".into());
        };
        if args.delimiter() != Delimiter::Parenthesis {
            return Err("expected parenthesized derive arguments".into());
        }
        let mut args = args.stream().into_iter();
        let Some(TokenTree::Ident(name)) = args.next() else {
            return Err("expected derive name".into());
        };
        if flux_syntax::LexedStr::with_edition(&name.to_string(), Edition::E2024).kind(0)
            != flux_syntax::SyntaxKind::IDENT
        {
            return Err("expected a derive identifier".into());
        }
        let mut helpers = Vec::new();
        let comma = |token: &TokenTree| matches!(token, TokenTree::Punct(p) if p.as_char() == ',');
        let rest: Vec<_> = args.collect();
        if !rest.is_empty() {
            if !comma(&rest[0]) {
                return Err("expected `,` after derive name".into());
            }
            if rest.len() > 1 {
                let helper = match &rest[1..] {
                    [TokenTree::Ident(name), TokenTree::Group(group)] if name == "attributes" => {
                        group
                    }
                    [TokenTree::Ident(name), TokenTree::Group(group), trailing]
                        if name == "attributes" && comma(trailing) =>
                    {
                        group
                    }
                    _ => return Err("expected derive helper attributes".into()),
                };
                if helper.delimiter() != Delimiter::Parenthesis {
                    return Err("expected parenthesized helper attributes".into());
                }
                let mut want_name = true;
                for token in helper.stream() {
                    match token {
                        TokenTree::Ident(ident) if want_name => {
                            if flux_syntax::LexedStr::with_edition(
                                &ident.to_string(),
                                Edition::E2024,
                            )
                            .kind(0)
                                != flux_syntax::SyntaxKind::IDENT
                            {
                                return Err("expected a helper identifier".into());
                            }
                            helpers.push(ident.to_string());
                            want_name = false;
                        }
                        token if !want_name && comma(&token) => want_name = true,
                        _ => return Err("expected comma-separated helper names".into()),
                    }
                }
            }
        }
        (name.to_string(), helpers)
    } else {
        (function.clone(), Vec::new())
    };
    Ok(Some(Export {
        name,
        function,
        kind,
        helpers,
    }))
}

/// Registers a local executable through HIR's shared host-expander interface.
pub fn descriptors(executable: &Path, exports: Vec<Export>) -> Vec<ProcMacro> {
    let identity = super::flib::HostIdentity::local(executable).ok();
    let executable = identity.as_ref().map_or_else(
        || executable.to_owned(),
        |identity| identity.local_path().to_owned(),
    );
    let catalog = Arc::new(Catalog::new(SessionProtocol::Pipe));
    exports
        .into_iter()
        .map(|export| ProcMacro {
            name: Symbol::intern(&export.name),
            kind: export.kind,
            helpers: Some(export.helpers.iter().map(|s| Symbol::intern(s)).collect()),
            expander: Arc::new(LocalHost {
                identity: identity.clone(),
                executable: executable.clone(),
                name: export.name,
                catalog: Some(catalog.clone()),
            }),
        })
        .collect()
}

#[derive(Debug)]
struct LocalHost {
    executable: PathBuf,
    name: String,
    identity: Option<super::flib::HostIdentity>,
    catalog: Option<Arc<Catalog>>,
}

pub(super) fn restore_host(
    identity: super::flib::HostIdentity,
    name: String,
    catalog: Option<Arc<Catalog>>,
) -> Arc<dyn ProcMacroExpander> {
    Arc::new(LocalHost {
        executable: identity.local_path().to_owned(),
        name,
        identity: Some(identity),
        catalog,
    })
}
impl ProcMacroExpander for LocalHost {
    fn flib_descriptor(&self) -> Option<Vec<u8>> {
        self.identity.as_ref()?.descriptor(&self.name).ok()
    }
    fn expand(&self, invocation: ProcMacroInput) -> Result<Vec<ProcMacroToken>, String> {
        if let Some(identity) = &self.identity {
            identity.verify()?;
        }
        let mut frame = if self.catalog.is_some() {
            Frame::relative(&invocation)
        } else {
            Frame::absolute()
        };
        let body = input_tokens(&invocation.tokens, &mut frame)?;
        let attributes = input_tokens(
            invocation.attributes.as_deref().unwrap_or_default(),
            &mut frame,
        )?;
        let output = if let Some(catalog) = &self.catalog {
            let request = cache::Request {
                name: self.name.clone(),
                attributes: attributes.to_wire(),
                input: body.to_wire(),
                call: frame.call(&invocation),
                mixed_context: frame.context(invocation.mixed_context),
            };
            let reuse = || {
                let hash = self.identity.as_ref()?.local_hash();
                Some((*hash, cache::purity(&self.executable, hash)?))
            };
            flux_metadata::flib::time("macro host expansion", || {
                catalog.expand(&self.executable, request, frame.origin, &invocation, reuse)
            })?
        } else {
            execute(
                &self.executable,
                &self.name,
                attributes,
                body,
                &invocation,
                std::time::Duration::from_secs(60),
            )?
        };
        if let Some(identity) = &self.identity {
            identity.verify()?;
        }
        output_tokens(output, &invocation, &frame)
    }

    fn end_crate(
        &self,
        invocation_crate: u32,
        current_dir: &Path,
        environment: &BTreeMap<String, String>,
    ) {
        if let Some(catalog) = &self.catalog {
            catalog.end(invocation_crate, current_dir, environment);
        }
    }

    /// Flux's `proc_macro` has no `tracked` API, so a host reports no inputs.
    /// As with Cargo, its consumers are fresh until their sources, their
    /// dependencies or the host change; files and variables the host reads on
    /// its own go unnoticed. A host without an identity cannot be checked.
    fn expand_with_tracking(
        &self,
        input: ProcMacroInput,
    ) -> Result<flux_hir::ProcMacroExpansion, String> {
        Ok(flux_hir::ProcMacroExpansion {
            no_tracked_inputs: self.identity.is_some(),
            tokens: self.expand(input)?,
        })
    }
}

#[derive(Debug)]
struct ExchangeDirectory(PathBuf);

impl ExchangeDirectory {
    fn create() -> Result<Self, String> {
        Self::create_in(&std::env::temp_dir())
    }

    fn create_in(parent: &Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        for _ in 0..1024 {
            let directory = parent.join(format!(
                "flux-local-proc-{pid}-{}",
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&directory) {
                Ok(()) => {
                    let mut exchange = Self(directory);
                    exchange.0 = exchange
                        .0
                        .canonicalize()
                        .map_err(|error| error.to_string())?;
                    return Ok(exchange);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("cannot create procedural macro request: {error}"));
                }
            }
        }
        Err("cannot allocate procedural macro exchange directory".into())
    }
}

impl Drop for ExchangeDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn execute(
    executable: &Path,
    name: &str,
    attributes: TokenStream,
    input: TokenStream,
    invocation: &ProcMacroInput,
    timeout: std::time::Duration,
) -> Result<TokenStream, String> {
    use std::time::{Duration, Instant};
    let files = ExchangeDirectory::create()?;
    let attr = files.0.join("attribute");
    let source = files.0.join("input");
    let output = files.0.join("output");
    let snapshot = files.0.join("source");
    std::fs::write(&attr, attributes.to_wire())
        .and_then(|()| std::fs::write(&source, input.to_wire()))
        .and_then(|()| std::fs::write(&snapshot, invocation.source.text()))
        .map_err(|e| format!("cannot write procedural macro request: {e}"))?;
    let mut child = flux_codegen::jit::command(executable)
        .arg(name)
        .arg(&attr)
        .arg(&source)
        .arg(&output)
        .current_dir(&invocation.current_dir)
        .envs(&invocation.environment)
        .env("FLUX_PROC_MACRO_NAME", name)
        .env("FLUX_PROC_MACRO_ATTRIBUTE", &attr)
        .env("FLUX_PROC_MACRO_INPUT", &source)
        .env("FLUX_PROC_MACRO_OUTPUT", &output)
        .env("FLUX_PROC_MACRO_SOURCE", &snapshot)
        .env("FLUX_PROC_MACRO_SOURCE_PATH", &invocation.source.path)
        .env(
            "FLUX_PROC_MACRO_MIXED_CONTEXT",
            invocation.mixed_context.to_string(),
        )
        .env(
            "FLUX_PROC_MACRO_SOURCE_COORDINATES",
            format!(
                "{} {} {}",
                invocation.range_base,
                invocation.call.start(),
                invocation.call.end()
            ),
        )
        .spawn()
        .map_err(|e| format!("cannot run procedural macro: {e}"))?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => format!("cannot wait for procedural macro: {error}"),
                    _ => "procedural macro host timed out".into(),
                });
            }
        }
    };
    if !status.success() {
        return Err(format!("procedural macro `{name}` failed ({status})"));
    }
    read_output(&output)
}

fn read_output(output: &Path) -> Result<TokenStream, String> {
    parse_output(&read_output_bytes(output)?)
}

fn read_output_bytes(output: &Path) -> Result<Vec<u8>, String> {
    if std::fs::metadata(output)
        .map_err(|e| format!("cannot read procedural macro output: {e}"))?
        .len()
        > 64 * 1024 * 1024
    {
        return Err("procedural macro output exceeds protocol limit".into());
    }
    std::fs::read(output).map_err(|e| format!("cannot read procedural macro output: {e}"))
}

fn parse_output(bytes: &[u8]) -> Result<TokenStream, String> {
    TokenStream::from_wire(bytes).map_err(|e| e.to_string())
}

/// How one request names source positions and hygiene contexts to its host.
///
/// A host that serves a session sees positions counted from the lowest one
/// in its request, and contexts numbered in the order the request first
/// uses them. Its request is then the same bytes wherever an edit moves the
/// invocation and whichever contexts this run allocated, which is what lets
/// a recorded reply answer it.
struct Frame {
    /// The source position sent as [`flux_proc_macro::__FLUX_SOURCE_POSITIONS`].
    origin: Option<u32>,
    /// Contexts by the number the host sees, or the contexts themselves.
    contexts: Option<Vec<u32>>,
}

impl Frame {
    /// Positions and contexts as this compiler numbers them.
    fn absolute() -> Self {
        Self {
            origin: None,
            contexts: None,
        }
    }

    fn relative(invocation: &ProcMacroInput) -> Self {
        let marker = flux_proc_macro::__FLUX_SOURCE_POSITIONS;
        // An end of zero is a token with no place, which stays one.
        let ranges = std::iter::once(invocation.call)
            .chain(
                invocation
                    .tokens
                    .iter()
                    .chain(invocation.attributes.iter().flatten())
                    .map(|token| token.origin.range),
            )
            .filter(|range| range.end() != 0);
        let (mut low, mut high) = (u32::MAX, 0);
        for range in ranges {
            low = low.min(range.start());
            high = high.max(range.end());
        }
        Self {
            // Positions the marker cannot hold stay absolute.
            origin: (low <= high && high < marker).then_some(low),
            contexts: Some(vec![0]),
        }
    }

    fn position(&self, position: u32) -> u32 {
        match self.origin {
            Some(origin) if position >= origin => {
                position - origin + flux_proc_macro::__FLUX_SOURCE_POSITIONS
            }
            _ => position,
        }
    }

    fn context(&mut self, context: u32) -> u32 {
        let Some(contexts) = &mut self.contexts else {
            return context;
        };
        let known = contexts.iter().position(|&known| known == context);
        known.unwrap_or_else(|| {
            contexts.push(context);
            contexts.len() - 1
        }) as u32
    }

    fn span(&mut self, start: u32, end: u32, context: u32) -> Span {
        let context = self.context(context);
        if end == 0 {
            Span::with_context(start, end, context)
        } else {
            Span::with_context(self.position(start), self.position(end), context)
        }
    }

    fn token(&mut self, token: &ProcMacroToken) -> Span {
        self.span(
            token.origin.range.start(),
            token.origin.range.end(),
            token.origin.ctxt,
        )
    }

    /// The call site as the host sees it.
    fn call(&self, invocation: &ProcMacroInput) -> (u32, u32) {
        let call = invocation.call;
        if call.end() == 0 {
            (call.start(), call.end())
        } else {
            (self.position(call.start()), self.position(call.end()))
        }
    }

    /// The source range of a span the host returned with a nonzero end.
    fn range(&self, span: Span) -> TextRange {
        let marker = flux_proc_macro::__FLUX_SOURCE_POSITIONS;
        let restore = |position: u32| match self.origin {
            Some(origin) if position >= marker => position - marker + origin,
            _ => position,
        };
        TextRange::new(restore(span.byte_start()), restore(span.byte_end()))
    }

    /// The context the host named, if the request gave it one.
    fn restore_context(&self, context: u32) -> Option<u32> {
        match &self.contexts {
            Some(contexts) => contexts.get(context as usize).copied(),
            None => Some(context),
        }
    }
}
fn identifier(text: &str, span: Span) -> Result<Ident, String> {
    let raw = text.strip_prefix("r#");
    let name = raw.unwrap_or(text);
    if !flux_proc_macro::is_identifier(name)
        || (raw.is_some() && matches!(name, "self" | "super" | "crate" | "Self"))
    {
        return Err("invalid identifier in procedural macro input".into());
    }
    Ok(if raw.is_some() {
        Ident::new_raw(name, span)
    } else {
        Ident::new(name, span)
    })
}
fn is_open(kind: SyntaxKind) -> bool {
    matches!(kind, T!['('] | T!['['] | T!['{'])
}
fn is_close(kind: SyntaxKind) -> bool {
    matches!(kind, T![')'] | T![']'] | T!['}'])
}
fn input_tokens(tokens: &[ProcMacroToken], frame: &mut Frame) -> Result<TokenStream, String> {
    fn read(
        tokens: &[ProcMacroToken],
        cursor: &mut usize,
        close: Option<SyntaxKind>,
        depth: usize,
        frame: &mut Frame,
    ) -> Result<TokenStream, String> {
        if depth > 128 {
            return Err("proc-macro token nesting limit exceeded".into());
        }
        let mut output = Vec::new();
        while let Some(token) = tokens.get(*cursor) {
            if Some(token.kind) == close {
                *cursor += 1;
                return Ok(output.into_iter().collect());
            }
            *cursor += 1;
            let group = match token.kind {
                T!['('] => Some((Delimiter::Parenthesis, T![')'])),
                T!['['] => Some((Delimiter::Bracket, T![']'])),
                T!['{'] => Some((Delimiter::Brace, T!['}'])),
                _ => None,
            };
            if let Some((delimiter, close)) = group {
                let stream = read(tokens, cursor, Some(close), depth + 1, frame)?;
                let delimiter = if token.origin.range.is_empty()
                    && token.origin.group != TokenOrigin::SYNTHETIC
                    && delimiter == Delimiter::Parenthesis
                {
                    Delimiter::None
                } else {
                    delimiter
                };
                let mut group = Group::new(delimiter, stream);
                group.set_span(frame.span(
                    token.origin.range.start(),
                    tokens[cursor.saturating_sub(1)].origin.range.end(),
                    token.origin.ctxt,
                ));
                output.push(TokenTree::Group(group));
            } else if is_close(token.kind) {
                return Err("unexpected closing delimiter in procedural macro input".into());
            } else if token.kind == SyntaxKind::LIFETIME_IDENT {
                let mut quote = Punct::new('\'', Spacing::Joint);
                quote.set_span(frame.token(token));
                output.push(TokenTree::Punct(quote));
                output.push(TokenTree::Ident(identifier(
                    token.text.trim_start_matches('\''),
                    frame.token(token),
                )?));
            } else if token.kind.is_literal() {
                let mut text = token.text.clone();
                let mut span = frame.token(token);
                if !matches!(
                    token.kind,
                    SyntaxKind::INT_NUMBER | SyntaxKind::FLOAT_NUMBER
                ) && token.joint
                    && let Some(next) = tokens.get(*cursor)
                    && (next.kind == SyntaxKind::IDENT || next.kind.is_keyword())
                    && next.origin.group == token.origin.group
                    && next.origin.ctxt == token.origin.ctxt
                    && (token.origin.range.end() == next.origin.range.start()
                        || token.origin.range == next.origin.range)
                {
                    if next.text.starts_with("r#") {
                        return Err(
                            "raw-identifier literal suffix boundaries are not supported yet".into(),
                        );
                    }
                    text.push_str(&next.text);
                    span = frame.span(
                        token.origin.range.start(),
                        next.origin.range.end(),
                        token.origin.ctxt,
                    );
                    *cursor += 1;
                }
                let mut literal = Literal::from_str(&text).map_err(|e| e.to_string())?;
                literal.set_span(span);
                output.push(TokenTree::Literal(literal));
            } else if token.kind.is_punct() && token.kind != T![_] {
                let mut chars = token.text.chars().peekable();
                while let Some(ch) = chars.next() {
                    let joint = chars.peek().is_some()
                        || token.joint
                            && tokens.get(*cursor).is_some_and(|next| {
                                next.kind.is_punct() && !is_open(next.kind) && !is_close(next.kind)
                            });
                    let mut punct = Punct::new(
                        ch,
                        if joint {
                            Spacing::Joint
                        } else {
                            Spacing::Alone
                        },
                    );
                    punct.set_span(frame.token(token));
                    output.push(TokenTree::Punct(punct));
                }
            } else {
                output.push(TokenTree::Ident(identifier(
                    &token.text,
                    frame.token(token),
                )?));
            }
        }
        if close.is_some() {
            Err("unclosed delimiter in procedural macro input".into())
        } else {
            Ok(output.into_iter().collect())
        }
    }
    read(tokens, &mut 0, None, 0, frame)
}

fn output_tokens(
    output: TokenStream,
    invocation: &ProcMacroInput,
    frame: &Frame,
) -> Result<Vec<ProcMacroToken>, String> {
    /// What a reply needs besides its tokens: where it goes, and the kinds
    /// of the single-token texts already lexed, which a reply repeats often.
    struct Reply<'a> {
        invocation: &'a ProcMacroInput,
        frame: &'a Frame,
        kinds: std::collections::HashMap<String, SyntaxKind>,
    }
    fn push(
        out: &mut Vec<ProcMacroToken>,
        text: String,
        span: Span,
        joint: bool,
        reply: &mut Reply<'_>,
    ) -> Result<(), String> {
        let (invocation, frame) = (reply.invocation, reply.frame);
        if out.len() > 1_000_000 {
            return Err("host token output limit exceeded".into());
        }
        let origin = TokenOrigin {
            range: if span.byte_end() != 0 {
                frame.range(span)
            } else {
                invocation.call
            },
            group: TokenOrigin::SYNTHETIC,
            ctxt: frame
                .restore_context(span.context())
                .ok_or("unknown source context from local procedural macro")?,
        };
        if text == "'" {
            out.push(ProcMacroToken {
                edition: invocation.source.edition,
                kind: SyntaxKind::ERROR,
                text,
                joint,
                origin,
            });
            return Ok(());
        }
        if let Some(&kind) = reply.kinds.get(&text) {
            out.push(ProcMacroToken {
                edition: invocation.source.edition,
                kind,
                text,
                joint,
                origin,
            });
            return Ok(());
        }
        let lexed = flux_syntax::LexedStr::with_edition(&text, invocation.source.edition);
        if !lexed.errors().is_empty() || (0..lexed.len()).any(|i| lexed.kind(i).is_trivia()) {
            return Err("invalid token from local procedural macro".into());
        }
        if lexed.len() == 1 {
            reply.kinds.insert(text.clone(), lexed.kind(0));
        }
        let significant: Vec<_> = (0..lexed.len())
            .filter(|&i| !lexed.kind(i).is_trivia())
            .collect();
        for (position, &index) in significant.iter().enumerate() {
            out.push(ProcMacroToken {
                edition: invocation.source.edition,
                kind: lexed.kind(index),
                text: lexed.token_text(index).into(),
                joint: if position + 1 == significant.len() {
                    joint
                } else {
                    lexed.kind(index) != SyntaxKind::MINUS
                },
                origin,
            });
        }
        Ok(())
    }
    fn flatten(
        stream: TokenStream,
        out: &mut Vec<ProcMacroToken>,
        reply: &mut Reply<'_>,
        depth: usize,
    ) -> Result<(), String> {
        let invocation = reply.invocation;
        if depth > 128 {
            return Err("host token output nesting limit exceeded".into());
        }
        for token in stream {
            match token {
                TokenTree::Group(group) => {
                    let (open, close) = match group.delimiter() {
                        Delimiter::Parenthesis | Delimiter::None => ("(", ")"),
                        Delimiter::Brace => ("{", "}"),
                        Delimiter::Bracket => ("[", "]"),
                    };
                    let (delimiter, span) = (group.delimiter(), group.span());
                    let span_close = group.span_close();
                    push(
                        out,
                        open.into(),
                        if span.byte_end() == 0 {
                            span
                        } else {
                            group.span_open()
                        },
                        false,
                        reply,
                    )?;
                    if delimiter == Delimiter::None
                        && let Some(token) = out.last_mut()
                    {
                        token.origin.range = TextRange::empty(invocation.call.start());
                        token.origin.group = 1;
                    }
                    flatten(group.__flux_into_stream(), out, reply, depth + 1)?;
                    push(
                        out,
                        close.into(),
                        if span.byte_end() == 0 {
                            span
                        } else {
                            span_close
                        },
                        false,
                        reply,
                    )?;
                    if delimiter == Delimiter::None
                        && let Some(token) = out.last_mut()
                    {
                        token.origin.range = TextRange::empty(invocation.call.end());
                        token.origin.group = 1;
                    }
                }
                TokenTree::Ident(token) => {
                    let span = token.span();
                    push(out, token.__flux_into_text(), span, false, reply)?
                }
                TokenTree::Literal(token) => {
                    let span = token.span();
                    push(out, token.__flux_into_text(), span, false, reply)?
                }
                TokenTree::Punct(token) => push(
                    out,
                    token.as_char().into(),
                    token.span(),
                    token.spacing() == Spacing::Joint,
                    reply,
                )?,
            }
        }
        Ok(())
    }
    let mut flat = Vec::new();
    let mut reply = Reply {
        invocation,
        frame,
        kinds: std::collections::HashMap::new(),
    };
    flatten(output, &mut flat, &mut reply, 0)?;
    let mut joined: Vec<ProcMacroToken> = Vec::with_capacity(flat.len());
    for token in flat {
        if let Some(previous) = joined.last_mut()
            && previous.text == "'"
            && previous.joint
            && (matches!(token.kind, SyntaxKind::IDENT | SyntaxKind::UNDERSCORE)
                || token.kind.is_keyword())
        {
            previous.text.push_str(&token.text);
            previous.kind = SyntaxKind::LIFETIME_IDENT;
            previous.joint = token.joint;
            previous.origin.ctxt = token.origin.ctxt;
        } else {
            joined.push(token);
        }
    }
    if joined.iter().any(|t| t.kind == SyntaxKind::ERROR) {
        return Err("unpaired lifetime punctuation from local macro".into());
    }
    let mut origins = std::collections::HashMap::new();
    let mut contexts = HashSet::from([0, invocation.mixed_context]);
    for token in invocation
        .tokens
        .iter()
        .chain(invocation.attributes.iter().flatten())
    {
        contexts.insert(token.origin.ctxt);
        origins
            .entry((token.origin.range, token.text.as_str(), token.origin.ctxt))
            .or_insert(token);
    }
    for token in &mut joined {
        if !contexts.contains(&token.origin.ctxt) {
            return Err("unknown source context from local procedural macro".into());
        }
        if let Some(original) =
            origins.get(&(token.origin.range, token.text.as_str(), token.origin.ctxt))
        {
            token.origin = original.origin;
            token.edition = original.edition;
        }
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "flux-local-adapter-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }
        fn input(&self, text: &str) -> ProcMacroInput {
            let mut db = flux_hir::SourceDb::new();
            let root = db.add(self.0.join("input.rs"), text);
            let lexed = flux_syntax::LexedStr::new(text);
            let indices: Vec<_> = (0..lexed.len())
                .filter(|&index| !lexed.kind(index).is_trivia())
                .collect();
            let tokens = indices
                .iter()
                .enumerate()
                .map(|(position, &index)| ProcMacroToken {
                    edition: Edition::E2024,
                    kind: lexed.kind(index),
                    text: lexed.token_text(index).into(),
                    joint: indices.get(position + 1).is_some_and(|&next| {
                        lexed.token_range(index).end() == lexed.token_range(next).start()
                    }),
                    origin: TokenOrigin {
                        range: lexed.token_range(index),
                        group: 17,
                        ctxt: 0,
                    },
                })
                .collect();
            ProcMacroInput {
                invocation_crate: 1,
                invocation_index: 0,
                tokens,
                attributes: None,
                source: db.shared(root),
                call: TextRange::new(0, text.len() as u32),
                range_base: 0,
                mixed_context: 42,
                environment: BTreeMap::new(),
                current_dir: self.0.clone(),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn input_roundtrip_preserves_source_provenance_and_lifetimes() {
        let fixture = Fixture::new();
        let invocation = fixture.input("r#type<'life> (value + 12)");
        for relative in [false, true] {
            let mut frame = if relative {
                Frame::relative(&invocation)
            } else {
                Frame::absolute()
            };
            let input = input_tokens(&invocation.tokens, &mut frame).unwrap();
            let output = output_tokens(input, &invocation, &frame).unwrap();
            assert_eq!(output.len(), invocation.tokens.len());
            for (actual, original) in output.iter().zip(&invocation.tokens) {
                assert_eq!(actual.text, original.text);
                assert_eq!(actual.kind, original.kind);
                assert_eq!(actual.origin, original.origin);
                assert_eq!(actual.edition, original.edition);
            }
        }
        let suffix = fixture.input("\"word\"custom");
        let mut frame = Frame::absolute();
        let input = input_tokens(&suffix.tokens, &mut frame).unwrap();
        let output = output_tokens(input, &suffix, &frame).unwrap();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].text, "\"word\"");
        assert!(output[0].joint);
        assert_eq!(output[1].text, "custom");
    }

    #[test]
    fn a_moved_invocation_sends_the_same_request_and_gets_its_own_positions_back() {
        let fixture = Fixture::new();
        let text = "struct S { field: u32 }";
        let at = |offset: u32, context: u32| {
            let mut invocation = fixture.input(text);
            for token in &mut invocation.tokens {
                let range = token.origin.range;
                token.origin.range = TextRange::new(range.start() + offset, range.end() + offset);
                token.origin.ctxt = context;
            }
            invocation.call = TextRange::new(offset, offset + text.len() as u32);
            invocation.mixed_context = context + 7;
            invocation
        };
        let request = |invocation: &ProcMacroInput, mut frame: Frame| {
            let wire = input_tokens(&invocation.tokens, &mut frame)
                .unwrap()
                .to_wire();
            let call = frame.call(invocation);
            let mixed = frame.context(invocation.mixed_context);
            (wire, call, mixed, frame)
        };
        // The same item further down the file, in a run that numbered its
        // hygiene contexts differently.
        let (near, far) = (at(40, 3), at(9000, 81));
        let (near_wire, near_call, near_mixed, near_frame) = request(&near, Frame::relative(&near));
        let (far_wire, far_call, far_mixed, far_frame) = request(&far, Frame::relative(&far));
        assert_eq!(near_wire, far_wire);
        assert_eq!(near_call, far_call);
        assert_eq!(near_mixed, far_mixed);
        let marker = flux_proc_macro::__FLUX_SOURCE_POSITIONS;
        assert_eq!(near_call, (marker, marker + text.len() as u32));
        // One reply names each invocation's own tokens and contexts.
        for (invocation, frame) in [(&near, &near_frame), (&far, &far_frame)] {
            let reply = TokenStream::from_wire(&near_wire).unwrap();
            let output = output_tokens(reply, invocation, frame).unwrap();
            assert_eq!(output.len(), invocation.tokens.len());
            for (actual, original) in output.iter().zip(&invocation.tokens) {
                assert_eq!(actual.origin, original.origin);
            }
            let mixed = Ident::new("made", Span::with_context(0, 0, near_mixed));
            let reply: TokenStream = [TokenTree::Ident(mixed)].into_iter().collect();
            let output = output_tokens(reply, invocation, frame).unwrap();
            assert_eq!(output[0].origin.range, invocation.call);
            assert_eq!(output[0].origin.ctxt, invocation.mixed_context);
            // A context the request never named is not one of this run's.
            let unknown = Ident::new("made", Span::with_context(0, 0, 9));
            let reply: TokenStream = [TokenTree::Ident(unknown)].into_iter().collect();
            assert!(output_tokens(reply, invocation, frame).is_err());
        }
        // Without the frame the two requests differ, as their positions do.
        let (near_absolute, ..) = request(&near, Frame::absolute());
        let (far_absolute, ..) = request(&far, Frame::absolute());
        assert_ne!(near_absolute, far_absolute);
        assert_ne!(near_absolute, near_wire);
    }

    #[test]
    fn a_frame_keeps_tokens_without_a_place_and_positions_it_cannot_shift() {
        let fixture = Fixture::new();
        let mut invocation = fixture.input("a b");
        for token in &mut invocation.tokens {
            let range = token.origin.range;
            token.origin.range = TextRange::new(range.start() + 10, range.end() + 10);
        }
        invocation.call = TextRange::new(10, 13);
        // A token with no place stays one, and does not move the origin.
        invocation.tokens[1].origin.range = TextRange::new(0, 0);
        let mut frame = Frame::relative(&invocation);
        assert_eq!(frame.origin, Some(10));
        let marker = flux_proc_macro::__FLUX_SOURCE_POSITIONS;
        assert_eq!(frame.token(&invocation.tokens[0]).byte_start(), marker);
        let placeless = frame.token(&invocation.tokens[1]);
        assert_eq!((placeless.byte_start(), placeless.byte_end()), (0, 0));
        // A position the macro made up comes back as it is.
        assert_eq!(frame.range(Span::new(3, 7)), TextRange::new(3, 7));
        assert_eq!(
            frame.range(Span::new(marker + 1, marker + 3)),
            TextRange::new(11, 13)
        );
        // Positions at or above the marker cannot be told from shifted ones.
        invocation.call = TextRange::new(marker, marker + 3);
        let absolute = Frame::relative(&invocation);
        assert_eq!(absolute.origin, None);
        assert_eq!(absolute.call(&invocation), (marker, marker + 3));
    }

    #[test]
    fn local_host_uses_invocation_environment_and_directory() {
        let fixture = Fixture::new();
        let source = fixture.0.join("macro.rs");
        std::fs::write(&source, r#"
use proc_macro::TokenStream;
#[proc_macro] pub fn context(_:TokenStream)->TokenStream {
    format!("{:?}", format!("{}|{}", std::env::var("LOCAL_ENV_TEST").unwrap_or_else(|_|"absent".into()), std::env::current_dir().unwrap().display())).parse().unwrap()
}
"#).unwrap();
        let exports = build_host(
            &source,
            "context",
            Edition::E2024,
            &fixture.0.join("host"),
            &[],
            &[],
            &fixture.0,
        )
        .unwrap();
        let expander = &exports[0].expander;
        let before = std::env::var_os("LOCAL_ENV_TEST");
        let mut invocation = fixture.input("");
        invocation
            .environment
            .insert("LOCAL_ENV_TEST".into(), "caller".into());
        let output = expander.expand(invocation).unwrap();
        assert_eq!(
            output[0].text,
            format!("{:?}", format!("caller|{}", fixture.0.display()))
        );
        let output = expander.expand(fixture.input("")).unwrap();
        let inherited = before
            .clone()
            .and_then(|value| value.into_string().ok())
            .unwrap_or_else(|| "absent".into());
        assert_eq!(
            output[0].text,
            format!("{:?}", format!("{inherited}|{}", fixture.0.display()))
        );
        assert_eq!(std::env::var_os("LOCAL_ENV_TEST"), before);
    }

    #[test]
    fn recorded_replies_follow_the_request_order_and_end_when_a_host_differs() {
        let fixture = Fixture::new();
        let source = fixture.0.join("macro.rs");
        std::fs::write(
            &source,
            r#"
use proc_macro::TokenStream;
use std::sync::atomic::{AtomicU32, Ordering};
static NEXT: AtomicU32 = AtomicU32::new(0);
#[proc_macro] pub fn serial(_: TokenStream) -> TokenStream {
    format!("{}u32", NEXT.fetch_add(1, Ordering::Relaxed)).parse().unwrap()
}
#[proc_macro] pub fn echo(input: TokenStream) -> TokenStream { input }
#[proc_macro] pub fn process(_: TokenStream) -> TokenStream {
    format!("{}u32", std::process::id()).parse().unwrap()
}
"#,
        )
        .unwrap();
        let built = build_host(
            &source,
            "stateful",
            Edition::E2024,
            &fixture.0.join("host"),
            &[],
            &[],
            &fixture.0,
        )
        .unwrap();
        let exports: Vec<Export> = built
            .iter()
            .map(|export| Export {
                name: export.name.as_str().to_owned(),
                function: export.name.as_str().to_owned(),
                kind: export.kind,
                helpers: Vec::new(),
            })
            .collect();
        drop(built);
        let executable = fixture.0.join("host/host");
        let hash = flux_metadata::flib::digest(&std::fs::read(&executable).unwrap());
        let pure = Purity {
            reads_environment: false,
        };
        // One compiler run: a new catalog, whose session ends with it.
        let run = |calls: &[(&str, &str)]| -> Vec<String> {
            let macros = descriptors(&executable, exports.clone());
            calls
                .iter()
                .map(|(name, input)| {
                    let expander = &macros
                        .iter()
                        .find(|export| export.name.as_str() == *name)
                        .unwrap()
                        .expander;
                    let output = expander.expand(fixture.input(input)).unwrap();
                    output.iter().map(|token| token.text.as_str()).collect()
                })
                .collect()
        };
        let recorded = || {
            std::fs::read_dir(fixture.0.join("host"))
                .unwrap()
                .any(|entry| {
                    let name = entry.unwrap().file_name();
                    name.to_string_lossy().starts_with("expansions-")
                })
        };

        // Without a record of what the host can read, nothing is kept.
        assert_eq!(run(&[("serial", ""), ("serial", "")]), ["0u32", "1u32"]);
        assert!(!recorded());

        record_purity(&executable, pure).unwrap();
        let first = [("serial", ""), ("echo", "a"), ("serial", "")];
        assert_eq!(run(&first), ["0u32", "a", "1u32"]);
        assert!(recorded());
        assert_eq!(run(&first), ["0u32", "a", "1u32"]);
        // A changed request in the middle: the host starts there, after
        // receiving the first request again, so it counts on from it.
        let second = [
            ("serial", ""),
            ("echo", "b"),
            ("serial", ""),
            ("serial", ""),
        ];
        assert_eq!(run(&second), ["0u32", "b", "1u32", "2u32"]);
        assert_eq!(run(&second), ["0u32", "b", "1u32", "2u32"]);
        // A request that only comes earlier changes every later reply.
        let third = [
            ("serial", ""),
            ("serial", ""),
            ("echo", "b"),
            ("serial", ""),
        ];
        assert_eq!(run(&third), ["0u32", "1u32", "b", "2u32"]);

        // This host names its process, which the record above denies. Its
        // reply is reused until a later request needs the host itself.
        let process = run(&[("process", ""), ("echo", "a")]);
        assert_eq!(run(&[("process", ""), ("echo", "a")]), process);
        // When it receives the request again it answers differently. The
        // reply this run already used cannot be taken back, so the run fails.
        let macros = descriptors(&executable, exports.clone());
        let expander = |name: &str| {
            let found = macros.iter().find(|export| export.name.as_str() == name);
            &found.unwrap().expander
        };
        let reused = expander("process").expand(fixture.input("")).unwrap();
        assert_eq!(reused[0].text, process[0]);
        let error = expander("echo").expand(fixture.input("c")).unwrap_err();
        assert!(error.contains("did not repeat its reply"), "{error}");
        drop(macros);
        // The host has no record and no replies any more.
        assert_eq!(cache::purity(&executable, &hash), None);
        let live = run(&[("process", ""), ("echo", "c")]);
        assert_ne!(live[0], process[0]);
        assert_ne!(run(&[("process", ""), ("echo", "c")])[0], live[0]);
    }

    #[test]
    #[cfg(unix)]
    fn timed_out_host_is_killed_and_reaped() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new();
        let script = fixture.0.join("host");
        std::fs::write(
            &script,
            "#!/bin/sh\necho $$ > \"$PID_FILE\"\nexec /bin/sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pid_file = fixture.0.join("pid");
        let mut invocation = fixture.input("");
        invocation
            .environment
            .insert("PID_FILE".into(), pid_file.to_str().unwrap().into());
        // The shell needs time to start and write the PID we check below.
        let timeout = std::time::Duration::from_secs(2);
        for protocol in [
            None,
            Some(SessionProtocol::Marker),
            Some(SessionProtocol::Pipe),
        ] {
            let error = if let Some(protocol) = protocol {
                let mut host = session::Session::start(
                    &script,
                    &invocation.current_dir,
                    &invocation.environment,
                    protocol,
                )
                .unwrap();
                let request = cache::Request {
                    name: "hang".into(),
                    attributes: TokenStream::new().to_wire(),
                    input: TokenStream::new().to_wire(),
                    call: (0, 0),
                    mixed_context: 0,
                };
                let place = session::Place {
                    source: Arc::clone(&invocation.source),
                    range_base: 0,
                    origin: None,
                };
                host.expand(&request, &place, timeout)
                    .and_then(|(reply, _)| parse_output(&reply))
            } else {
                execute(
                    &script,
                    "hang",
                    TokenStream::new(),
                    TokenStream::new(),
                    &invocation,
                    timeout,
                )
            }
            .unwrap_err();
            assert!(error.contains("timed out"), "{error}");
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            assert!(
                !Command::new("/bin/kill")
                    .args(["-0", pid.trim()])
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "timed-out host still exists"
            );
            std::fs::remove_file(&pid_file).unwrap();
        }
    }

    #[test]
    #[cfg(unix)]
    fn exchange_directory_is_private_and_retries_collisions() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new();
        let first = ExchangeDirectory::create_in(&fixture.0).unwrap();
        let mode = std::fs::symlink_metadata(&first.0)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        // Pre-create the next candidate name to confirm AlreadyExists retry succeeds.
        let name = first.0.file_name().unwrap().to_str().unwrap();
        let seq: u64 = name.rsplit('-').next().unwrap().parse().unwrap();
        let collider = fixture.0.join(format!(
            "flux-local-proc-{}-{}",
            std::process::id(),
            seq + 1
        ));
        std::fs::create_dir(&collider).unwrap();
        let second = ExchangeDirectory::create_in(&fixture.0).unwrap();
        assert_ne!(second.0, collider);
    }
}
