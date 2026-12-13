# Repository guide for coding assistants

flux is an experimental compiler for a subset of Rust (edition 2024). Use
[CONTRIBUTING.md](CONTRIBUTING.md) for setup and validation;
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains the pipeline.

## Sources

- `crates/flux-syntax/`: syntax kinds, lexer, parser, tree building, and the
  typed AST (`src/ast/`), generated from `flux.ungram`.
- `crates/flux-sourcegen/`: generates `src/ast/generated.rs`; its tests
  check that parsed trees match `flux.ungram`.
- `crates/flux-hir/`: source files, item tree, def map (modules, imports,
  privacy) and HIR: bodies lowered from the AST with names resolved.
  Fixtures in `tests/data/{ok,err}` with `.hir`
  snapshots; `ok/` fixtures must also compile with rustc.
- `crates/flux-ty-ir/`: the type representation that the solver and the
  type checker share: interned `Ty`, predicates, `Signatures` and the
  region tables beside them. Data and pure functions only.
- `crates/flux-solve/`: trait solving outside bodies (elaboration,
  normalization, `impl` selection, whether a predicate holds, instance
  resolution) and the queries over `Signatures` and the item tree that
  type checking shares with it. It depends on `flux-ty-ir`, never on
  `flux-ty`; other crates call it through `flux_solve::`.
- `crates/flux-ty/`: type inference and checking per body, signature and
  bound resolution, and the `impl`, coherence and well-formedness checks.
  Fixtures in `tests/data/{ok,err}` with `.ty` snapshots; `ok/` fixtures
  must compile with rustc, and `err/` diagnostics should match rustc's.
- `crates/flux-mir/`: MIR built from typed HIR, the initialization and
  borrow checks, constant evaluation and rustc's overflow lints.
  Fixtures in `tests/data/{ok,err}` with `.mir` snapshots.
- `crates/flux-codegen/`: MIR to keel IR, objects and executables, through
  keel (a git dependency pinned in the root `Cargo.toml`).
- `library/core/`: flux's own `core`, written in flux and built into the
  compiler; every program can use it. It may define methods on primitive
  types, which no other crate may.
- `tests/run/`: programs compiled with both rustc and flux, whose output and
  exit status must match (`cargo test -p flux-cli --test run`, arm64 macOS).
- `crates/flux-difftest/`: differential testing (`just difftest`): random
  valid programs compiled by rustc and flux and compared, with a reducer.
  `tests/difftest/bugs/` holds minimized reproducers of what it found.
- `crates/flux-intern/`: global `Symbol` interner and predefined symbols.
- `crates/flux-arena/`: `DroplessArena` and typed `Arena<T>`/`Idx<T>`.
- `crates/flux-cli/`: the `fluxc` compiler binary (`lex`, `parse`, `hir`,
  `mir`, `check`, `build`, `run`) and the `flux` package manager (`build`,
  `test`, `package`, `fetch`).
- `crates/flux-proc-macro/`: token trees and the host process protocol for
  procedural macros.
- `crates/flux-syntax/tests/data/parser/`: parser fixtures. `ok/` must parse
  cleanly, `err/` must report errors; each `.rs` has a `.rast` snapshot.
- `examples/`: small programs for trying the CLI.
- Do not commit `target/` or `out/`.

## Conventions

- Rust stable, edition 2024, selected by `rust-toolchain.toml`. No MSRV.
- The parser reads token kinds only, never source text, and never panics on
  any input. The lexer and parser always make progress and always produce a
  tree whose text equals the input.
- flux accepts only valid Rust. When the parser accepts something rustc
  rejects (or the reverse), that is a bug unless docs/LANGUAGE.md lists it.
- Add grammar in the module for its construct (`items.rs`, `expressions.rs`,
  ...). New node kinds go in `syntax_kind.rs` under the matching section,
  and in `flux.ungram`; then run `just sourcegen`. Never edit
  `ast/generated.rs` by hand; accessors the generator cannot produce go in
  `ast/ext.rs`.
- Type checking does not happen on the AST: the AST is a typed view of
  syntax, and semantic analysis works on HIR lowered from it.
- Performance is a design goal: prefer flat arrays, 32-bit indices and
  interned symbols to pointers and owned strings, and measure claims with
  `just bench` (run it more than once; it varies by a few percent).
- `unsafe` lives in `flux-arena` and `flux-intern` only, apart from the two
  `keel_jit::MappedFile::open` calls in `flux-codegen/src/jit.rs`. Each block
  needs a `// SAFETY:` comment; changes in the two crates must pass
  `just miri`.
- Keep error messages short and lowercase, naming what was expected:
  "expected a type", "expected `;`".
- Syntax outside the supported subset must be reported ("X are not
  supported yet") where it is lowered, never ignored.

## Verification

Run checks appropriate to the change before finishing:

- Prefer the fast/component runner during development. Start with
  `just test-fast <component>` (`syntax`, `names`, `inference`, `borrowing`,
  `codegen`, or `library`), then run the exact regression target or case:
  `just test borrowing --target projected_pointer_regions --case containers`.
  Use `just test-component flux-mir` for the complete owning crate, or
  `just test-changed HEAD --list` to inspect affected downstream coverage.
- Smoke checks do not replace regression coverage. Run the relevant native
  comparison for semantic/codegen changes and the specific source graph when
  claiming a self-hosting milestone. Do not repeatedly run all graph audits
  while editing unrelated components.
- Run `just check` once after the implementation settles: format, clippy,
  the runner's unit tests, the complete suite (which covers every smoke
  target), and workspace `flux check`. Report which scope passed; never call
  a smoke pass full validation.
- Scripts and documentation use plain Cargo commands. When local `mbx` is
  installed, pass `--cargo mbx` to `scripts/test.py` for executed runner commands,
  and run direct Cargo commands through `mbx`.
- Parser changes: add or extend a fixture in `tests/data/parser/{ok,err}`,
  run `just snapshots`, and read the `.rast` diff to confirm the new tree.
  `cargo test -p flux-sourcegen` then checks the tree against
  `flux.ungram`.
- Semantic or codegen changes: add a program to `tests/run` that exercises
  them (results visible in output or the exit code) and run the harness.
- Larger grammar changes: `just corpus ~/.cargo/registry/src` and compare the
  error summary before and after; panics and lossy trees fail it.

Report the behavior changed, the validation run and remaining limitations.
Do not commit or push unless asked.
