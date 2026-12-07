# Package builds with local source dependencies

On arm64 macOS and x86-64 Linux, Flux can build a restricted Cargo package:
Linux requires an installed glibc C toolchain for runtime-file discovery.

```sh
flux package build --manifest-path /path/to/Cargo.toml [--bin NAME] [-O] [--timings]
flux package run --manifest-path /path/to/Cargo.toml [--bin NAME] [-O] [--timings] -- PROGRAM_ARGS
```

This is a manifest driver. Flux reads `Cargo.toml` directly, selects the binary
name and source path, and compiles its source, file modules and supported local
path dependencies through Flux and Keel. It does not invoke Cargo or resolve
registry/git packages. Ordinary target source always compiles with Flux. Local
macro hosts use the explicit host compiler described below. Use
`--macro-host-compiler flux` for supported dependency-free macro hosts when
rustc is also unavailable. This driver does not implement `RUSTC`, Cargo's
compiler protocol, rustc library metadata, or general Cargo compatibility.
Flux's existing language and embedded-library limitations still apply.

`--timings` prints compilation scopes to stderr, including package planning,
manifest loading and validation, source loading and backend phases. The package elapsed scope stops before program execution.
Nested scopes overlap and must not be added together; see the
[timing boundaries](ARCHITECTURE.md#compilation-timings).

The supported manifest subset is deliberately narrow:

- One standalone binary package and zero or more standalone local library
  dependencies, each with explicit edition 2018, 2021 or 2024. Edition 2021
  uses the deliberately restricted [documented subset](EDITION_2021.md).
  Workspace manifests, workspace membership and inherited fields are
  unsupported, including a single-member workspace. Enclosing workspaces are
  rejected even when their exclusion lists would make a package standalone.
- Package keys: `name`, `version`, `edition`, `authors`, `description`,
  `license`, `license-file`, `readme`, `repository`, `homepage`,
  `documentation`, `keywords`, `categories`, `publish`, `rust-version`,
  opaque `metadata`, target discovery booleans and `build = false`. Flux
  validates the supported field types; descriptive fields have no compiler effect.
- Inferred binary targets and explicit `[[bin]]` tables with only `name`
  and `path`. Select with `--bin` when there is more than one binary.
  `default-run` is unsupported. The selected name, with hyphens changed
  to underscores, is the compilation's crate name. `autobins = false` disables
  inferred binaries while keeping explicit targets. Files named `src/bin/NAME.rs`
  and directories named `src/bin/NAME/main.rs` supply inferred binaries.
- All discovered root targets must be supported binaries. Each dependency
  must expose exactly one ordinary library target, inferred from `src/lib.rs`
  or configured with `[lib]` containing only `name` and `path`. Unselected
  dependency binary/example/test/benchmark targets and their dev dependencies
  are not compiled or resolved. Local procedural macro dependencies may use
  `[lib] proc-macro = true`. Root libraries and custom-build targets remain
  unsupported.
- Normal `[dependencies]` entries support only `{ path = "..." }` and
  `{ path = "...", package = "..." }`. Transitive dependencies, renamed
  imports and shared diamond dependencies are supported. Canonical manifest
  paths identify crates; cycles and colliding import names are rejected.
  An unrenamed dependency uses its library target name; `package` selects
  a renamed dependency whose table key becomes the import name. Hyphens
  become underscores in Rust import names. The names `core`, `alloc` and
  `std` are reserved for the embedded libraries.
- No other top-level declarations or package/binary options. In
  particular, registry/git/version dependencies, build dependencies, normal
  target-specific dependencies, optional dependencies, feature/default-feature
  settings, nonempty declared features, profiles, patches, replacements, lints
  and Cargo unstable options are rejected. Root dev dependencies are also
  rejected. A `build.rs` is rejected unless `package.build = false` disables it.
- No nonempty Cargo configuration files: both `.cargo/config` and
  `.cargo/config.toml` in the package directory or any ancestor, plus
  `config` and `config.toml` in `CARGO_HOME` (default `$HOME/.cargo`), are
  parsed as TOML and rejected if they contain entries. An explicit
  `CARGO_HOME` must be absolute. Empty/comment-only
  files are allowed. Configuration checks start at the package directory;
  the caller's separate configuration ancestry does not participate.
- Environment options `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`,
  `RUSTDOCFLAGS`, `CARGO_ENCODED_RUSTDOCFLAGS`, `CARGO_INCREMENTAL`,
  and names beginning `CARGO_BUILD_`, `CARGO_TARGET_`, `CARGO_PROFILE_`
  or `CARGO_UNSTABLE_` are rejected, including empty values.
  Unknown command options (including `--target`, `--release`, `--features`,
  output overrides) are rejected by the CLI.

Exported `macro_rules!` macros support dependency aliases and transitive
reexports. `$crate` retains the defining crate's identity through nested,
forwarded and generated macros, including item and type expansion. It does
not bypass privacy. Item expansion is still sequential: lookup that requires
later imports or a general expansion/resolution fixed point may be rejected.
Predecessor lookup is checked against the completed module scopes so later
shadowing cannot silently select the wrong macro.

## Local procedural macro hosts

The standalone package driver builds local macro hosts without asking Cargo
to compile them. These hosts use the same HIR `ProcMacroExpander` interface,
macro namespace, helper handling and expansion paths as Cargo-built macros.
The Cargo-backed `flux build --cargo` driver retains its toolchain-server behavior.

The default local host compiler is rustc, invoked directly. To compile a
dependency-free macro host and its token runtime with Flux and Keel, use:

```sh
flux package run --manifest-path /path/to/Cargo.toml --macro-host-compiler flux
```

Flux mode does not invoke rustc and has no fallback. Its hosts support the
language and library subset Flux can compile. Package dependencies, qualified
or generic entry functions, and an enabled private `main` remain unsupported.
The default mode can compile transitive local host libraries and native
proc-macro dependencies used by those libraries or the macro root.

The host-side `flux-proc-macro` crate supplies the replacement `proc_macro`
token API. It is not a HIR dependency. Tokens preserve punctuation spacing,
source spans, lifetimes and transparent groups across a bounded binary file
protocol. Identifier constructors use Unicode XID classes and NFC.
`proc_macro::is_available()` reports the invocation context on the current
thread; it is false on threads spawned by the macro. `Span::source_text()`
returns `None` because the protocol carries ranges without source text.
`Literal::byte_character`, `byte_string` and `c_string` preserve literal bytes;
C strings support Unicode, escaped controls and non-UTF-8 bytes. Advanced
span hygiene operations remain unsupported. CLI semantic commands reject
non-NFC physical source identifiers until semantic name interning normalizes
them consistently; string and documentation contents remain unchanged.

Nested modules, `#[path]`, helper source/data includes and conditional exports
are supported. Export discovery reads explicit root functions. Entries
generated by source inclusion or declarative macros remain unsupported in
local mode. Helpers exposing sysroot `proc_macro` types cannot yet be shared
with the replacement token API. `syn`, `quote`, Serde and Clap derive support
is not implied. The unchanged published `default_new_macros 0.1.0` derive is
compared with rustc through both local host compilers.

Local hosts run in a new process for each invocation, with the invocation
environment overrides and current directory supplied by main's HIR interface.
A crate whose macros a local host expanded is fresh, as with Cargo, until its
sources, its dependencies or the host change. Flux's `proc_macro` has no
`tracked` API, so files and variables the host reads go unnoticed.
Protocol files are separate from stdout and stderr. Expansions have a
60-second deadline, a 64 MiB response limit and token/depth limits. Hosts are
not sandboxed. Host compilation in the default mode supplies the macro
package's `CARGO_MANIFEST_DIR`; Flux-built hosts use the compiler invocation's
environment for compile-time environment macros.

Artifacts live under `<package>/target/flux-host` and rebuild on every package
invocation. Target executables remain under `target/flux`. The local host
adapter does not change Cargo's persistent host state or its toolchain ABI.

## Package execution

`#![no_std]` library roots use core's type and macro preludes, without implicit
std/alloc types or printing macros. Explicit `extern crate alloc` or
`extern crate std` can opt into their APIs. Freestanding executable support
is not added: a no_std executable currently requires `extern crate std`.

Package builds retain each crate's selected edition and use Flux's current
host configuration: panic abort, no user features, no test configuration and
no emitted debug information. Backend optimization is off by default; `-O`
enables Keel optimization. `cfg(debug_assertions)` follows the manifest's
Cargo profile: `[profile.release] debug-assertions` with `-O` and
`[profile.dev] debug-assertions` without, defaulting to off and on as Cargo
does. `flux build` reads the same setting from the workspace manifest and also
applies it to build scripts and their `CARGO_CFG_DEBUG_ASSERTIONS`. The
profile's `codegen-units` bounds how many backend units a crate splits into;
`codegen-units = 1` compiles each crate as one module. Other profile settings
are not applied.

`flux build` also reads `[env]` and `rustflags` from Cargo configuration, and
`RUSTFLAGS`. It applies `--cfg` flags, ignores flags for lints, linking and
debug information, and rejects the rest.

The executable is written to `<package>/target/flux/<binary-name>`, separate
from Cargo's own artifacts. Every invocation rebuilds, including all
source modules and dependencies; no freshness or incremental cache is
claimed. Flux does not read or change `Cargo.lock`; local path manifests define
the graph. A failed build does not run a previously built executable. A package
run inherits the invoking working directory and environment, forwards arguments after
`--`, and returns the program's exit status (128 plus signal on Unix).
Existing `fluxc build FILE` and `fluxc run FILE` retain their behavior.

`flux run` builds the selected package and runs its one binary in the current
directory, with arguments after `--`. `--bin` picks a binary when there are
several.

## JIT images

`flux build --jit`, `flux run --jit` and `flux test --jit` write each binary
and test harness as a JIT image instead of linking it, on arm64 macOS. An
image starts with the line `#!<fluxc> __jit-exec`, followed by the
program's object files and native library requests. Starting the image, as a
test runner or `CARGO_BIN_EXE_*` user would start an executable, runs fluxc,
which loads the objects into memory with keel's JIT and calls `main` on its
main thread. The link is skipped. Native libraries are opened the way the
linker would find them. Libraries are built the same with and without
`--jit`, so switching rebuilds only binaries.

`std::env::current_exe()` names the image, so a program can start itself
again. `fluxc build --jit FILE` writes one file's image. `fluxc run --jit FILE`
compiles one file and runs it in the compiler's process without writing an
image; there `current_exe()` names fluxc.
`--compiler-output FILE` sends the compiler's diagnostics to a file so that
stderr holds only the program's.

## Checking

`flux check` runs the same plan as `flux build`, but stops each crate after
type checking and MIR building, which includes borrow checking and the
unsafe-operation checks. It does not monomorphize, lower or link. Build
scripts and procedural macro hosts are still compiled and run, because
checking the crates that use them needs their output. Errors that appear only
during monomorphization or linking are reported by `flux build` alone.

It selects targets as `flux build` does: by default the library and every
binary. `--tests` checks unit and integration tests instead, with `cfg(test)`
and dev-dependencies, as `flux test` builds them.

Libraries are checked into metadata-only artifacts in `target/flux/<profile>/deps`.
They sit beside a build's artifacts, so `flux check` and `flux build` don't
replace each other's outputs. Whole-program builds use their own metadata-only
artifacts, which retain the closure bodies that their code generation reads.
A checked binary or test records its result in
`target/flux/<profile>/check-<panic strategy>-<target>`. A library whose
interface is unchanged leaves its dependents fresh, as in builds. A checked
library's interface leaves out the closures of ordinary function bodies,
because its dependents generate no code. `--timings` prints the planning and
per-crate phases, as for `flux build`.

## Build daemon

`flux daemon` starts a compiler process that runs `flux build`, `flux check`,
`flux run` and `flux test` for other shells and keeps what it lowered between
builds. It listens on a socket in the temporary directory, named after the
`fluxc` executable, or on `FLUX_DAEMON_SOCKET`. These commands use a listening
daemon, which runs the command with the client's standard streams, arguments
and working directory. Without one, they run by themselves. `FLUX_DAEMON=0`
skips the daemon. The daemon sends the binary that `flux run` starts and the
harnesses that `flux test` starts back to the client, which runs them, so a
long-running program neither holds the daemon nor misses the client's signals.
Doctest examples still run in the daemon.

The daemon serves only clients whose environment equals its own, apart from
shell and terminal session variables, because build scripts and `env!` read
the environment; other clients build by themselves and print a note. It runs
one build at a time and stops when `fluxc` or its staged built-in libraries
change on disk. Interrupting a client does not stop a build already running in
the daemon.

Between requests the daemon polls the Rust sources and manifests of the local
packages its last build planned, and the lockfile. Once they have changed and
then stayed unchanged for one poll, it runs that build or check again with its
output discarded. The next `flux build` or `flux check` still runs in full and
prints its own output, but finds the crates fresh. A request that arrives during a background build
waits for it. `flux daemon --no-watch` turns this off.

The daemon reuses lowered code in unoptimized whole programs, which are
executables with native link requests. After an edit to the body of a
non-generic function in a dependency, only that crate's functions outside its
interface are lowered again.

Between requests the daemon also keeps what it read from files that have not
changed for two seconds: source hashes, artifact identities and freshness
records. Each entry is
reused only while the file's device, inode, size, and modification and change
times stay the same.

With staged built-in libraries, the daemon also retains one decoded dependency
graph for checks, up to 256 MiB of encoded dependency metadata. Each check
verifies the current artifacts and reuses the graph only when their exact
checksums and load order match. Source crates extend their own item and
signature tables while borrowing the checked dependency MIR. The graph retains
procedural macro descriptors and verifies and restores the hosts for each
compilation.

The daemon also retains function inference results from its last successful
crate check. It reuses results for ordinary functions with unchanged lowered
bodies and source positions when the crate's declarations, resolved signatures,
and dependency checksums match. Each check still evaluates constants and runs
the MIR and borrow checks. Pass `--timings` to see how many results it reused.

Validate with `cargo test --offline -p flux-cli --test package`. The tests
block Cargo and rustc with rejecting executables on `PATH`; arm64 macOS tests
also compile and execute a path-library graph with a Flux-built proc macro.
Separate reference checks may use Cargo to locate cached upstream sources.

For example, a binary can use a local library:

```toml
[dependencies]
helpers = { path = "../helpers" }
```

```rust
fn main() {
    println!("{}", helpers::answer());
}
```

Flux loads dependency sources as separate crates with their own roots and
direct dependency scopes. Privacy, inherent-impl ownership, trait orphan
rules and crate/type identity are checked; a transitive dependency is not implicitly importable. All source bodies are
checked, then the reachable program is monomorphized and emitted through Keel
as one executable. Internal function/static symbols distinguish crates even
when their library target names match. No dependency `.rlib` or object
artifact is produced.
Separate compilation would additionally need Flux metadata for types, generics
and symbol identities; rustc `.rlib` metadata is not consumed.

The package tests also compile the unchanged compiler `rng.rs` as an ordinary
path library, exercise a generic call through a renamed diamond graph, and
verify dependency edits and failures cannot silently reuse an old executable.

The original cached `unicode-ident 1.0.27` package is compiled as a local
path dependency using its unchanged edition-2021 manifest and sources.
Classification counts and a digest across every Unicode scalar match rustc
with and without Flux optimization. The edition-2024 source-wrapper test
also remains. This does not add registry resolution or compilation of its
dev dependencies.

Unchanged `memchr 2.8.3` sources also compile and run through an explicit
edition-2024, feature-free path-library wrapper. A 32,640-case comparison covers
offsets, lengths, byte-search variants, counts, substring searches, cloned
finders and forward/reverse iterators; rustc and Flux agree with and without
optimization. Flux loads the dependency sources directly; it does not produce
or consume Rust rlibs. The test's rlibs belong only to the rustc oracle.
The original memchr manifest is still unsupported: feature selection, optional
registry dependencies and broader edition-2021 semantics remain separate work.

Unchanged `rustc-hash 2.1.3` sources compile through an explicit feature-free
edition-2024 wrapper. Default and seeded hashing agree with rustc for 129
lengths at four offsets, plus tuple/string hashing, in both optimization modes.
The package test rejects any rustc invocation during Flux builds; rlibs are
created only by the separate reference compiler. Its original manifest's
`default-features` option and edition-2021 while-let still remain unsupported.
