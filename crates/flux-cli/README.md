# flux-cli

`flux` manages packages. `fluxc` compiles individual source files. Both binaries
share the compiler library. Install them together: `flux` invokes its sibling
`fluxc` for package operations so artifact identities stay consistent.
Package builds use native planning by default;
`--cargo` explicitly selects the Cargo-backed host preparation route.

The `flux` package manager and `fluxc` compiler for [Flux](../../README.md),
an experimental compiler for a subset of Rust.

`fluxc print host` and `fluxc print cfg` report Flux’s native target and baseline
configuration without querying rustc. Resolution, planning and packages without
host tools do not require rustc. Flux compiles build scripts and their library
dependencies. Native macro hosts and their dependency graphs use Flux by default.
`--macro-host-compiler rustc` explicitly selects rustc for macro hosts.

```sh
fluxc lex file.rs      # tokens, trivia included
fluxc parse file.rs    # syntax tree and errors
fluxc check a.rs b.rs  # errors only; exits with 1 if there are any
```

## Native lockfile generation

```sh
flux generate-lockfile --manifest-path Cargo.toml
flux fetch --locked
flux build --offline -p flux-cli --bin fluxc --release
```

`generate-lockfile` resolves every package in the workspace and writes Cargo.lock
version 4 without invoking Cargo. It reads crates.io sparse-index metadata,
local manifests and git checkouts. It does not download registry archives or run
build scripts. Like Cargo's command, it reselects versions for the complete graph;
it does not preserve existing versions merely because they were locked.

Resolution backtracks across compatible version choices, unifies semver-compatible
releases, permits incompatible versions together, validates requested features,
and rejects dependency cycles and conflicting `links` declarations. Yanked
registry releases are excluded even if a previous lockfile used them. The lockfile
pass includes workspace development dependencies, all target conditions and all
workspace features, including implicit path members. Weak feature forwarding can
retain a lockfile edge without making that crate active in native build planning.
Edition 2024 workspace dependencies can override inherited default features.

Resolver 3 prefers Rust-version-compatible releases, using the lowest declared
workspace `rust-version`. Without a declared workspace Rust version, no MSRV
ceiling is inferred from the installed toolchain.
If no matching compatible release exists it can fall back to a newer requirement.
Resolver 1/2 defaults to allowing newer Rust requirements. Cargo configuration's
`resolver.incompatible-rust-versions` policy and `--ignore-rust-version` can change
this preference. Version choices can differ from Cargo for loose requirements
because the search order and workspace Rust-version heuristic are not identical.

Git dependencies support full commit IDs, advertised revisions, branches, tags
and the default branch. Branches and annotated tags are resolved to commit IDs;
lockfiles record the precise commits. Offline branch/tag resolution requires a
reference cached by a previous native resolution. Unadvertised short commit IDs
and arbitrary git revision expressions are not supported yet.

Sparse-index responses are validated and cached under `CARGO_HOME`. Each online
run refreshes the records it needs. `--index-url <URL>` selects a sparse mirror
with the same crates.io identities, including local file mirrors for testing.
`--offline` uses cached index records and considers only downloaded registry
releases. For the default endpoint it can also read Cargo's version 3 sparse-cache
format. Locked fetching alone does not populate an index cache.

Resolution completes before the lockfile is replaced by rename. Failure leaves
an existing lockfile unchanged. Semantically unchanged lockfiles retain their
original bytes. `--locked` checks the newly resolved graph without changing the
file and fails if it differs. A checksum change for an already locked registry
version also fails. Search is bounded to 100,000 decisions and a depth of 512.

Alternate registries, patch/replace overrides, workspace globs, artifact
dependencies and package-specific or precise updates are not supported yet.
Use `generate-lockfile`, then `fetch --locked`; automatic resolution during
`fetch` or native builds is not enabled.

Resolution has been checked against Cargo with ten regression cases and a fresh
98-package workspace graph on arm64 macOS and x86-64 Linux. An empty-cache macOS
run resolved from the public index, fetched the selected crate and built its
program with Cargo blocked. A separate snapshot built the updated compiler with
Flux; that generated compiler then resolved a graph requiring backtracking,
fetched it and built and ran it offline with Cargo blocked. The complete macOS
suite passed 478 targets. Both hosts passed workspace Clippy. Local evidence is
indexed by `out/lockfile-resolution-audit/proof.json`.

## Locked dependency fetching

```sh
flux fetch --locked --manifest-path Cargo.toml
flux fetch --locked --offline
flux build --offline -p flux-cli --bin fluxc --release
```

Fetching reads an existing Cargo.lock version 3 or 4 and downloads every locked
registry or git source, including optional dependencies and other platforms.
It does not select versions, query a registry index, run Cargo or rustc, or
change the lockfile. Path dependencies remain in their existing locations.
Native planning and builds stay offline; fetching is an explicit separate step.

Registry downloads use the crates.io download API and must match the lockfile's
SHA-256 checksum. Extraction checks tar header checksums and package identity,
rejects paths outside the package root, links, duplicate files and special
entries, and installs the completed tree by rename. Supported tar entries are
regular files, directories, GNU long paths and local PAX path/size records.
Archives are limited to 128 MiB compressed, 512 MiB uncompressed and 100,000
entries. Executable file bits are retained without privileged mode bits.
Temporary downloads and extraction trees are removed on failure. A verified
archive may remain cached if extraction fails.

Git sources use the exact 40-digit locked commit, not the current branch tip.
Submodules are fetched through Git using its normal transport policy. Sources
live under `CARGO_HOME` (default `~/.cargo`) beside existing Cargo cache entries.
Existing extracted trees and git checkouts retain the planner's trusted-cache
contract; fetching does not rehash every existing source file. A corrupt cached
archive fails checksum verification instead of being installed.

`--offline` reuses extracted sources, existing git checkouts or verified cached
registry archives. It can extract an archive without a download. Missing sources
fail without network access. Fetching uses `curl`, `gzip` and `git` from PATH as
needed; curl configuration files are disabled, and the default HTTPS endpoint
only follows HTTPS redirects. Git retains the user's credential helpers.

`--download-base <URL>` selects a mirror of the crates.io download API, appending
`/<name>/<version>/download`. HTTPS, HTTP and local file mirrors are accepted;
package identities and checksums still come from Cargo.lock. Alternate registry
identities, source replacement and patch/replace overrides are not supported yet.
Use `generate-lockfile` above to create or regenerate a crates.io lockfile.

Empty-cache fetching has been verified on arm64 macOS and x86-64 Linux for all
85 locked source packages in this repository. Both runs left Cargo.lock unchanged
with Cargo blocked, then replayed fetching and planning offline. The macOS run
built the optimized compiler from that fetched cache. The generated compiler
then fetched a registry crate and a pinned git dependency into another empty
cache, and built and ran their program offline with Cargo blocked. The complete
macOS suite passed 477 targets; both hosts passed the seven fetching regression
tests and workspace Clippy. Local evidence is indexed by
`out/locked-fetch-audit/proof.json`.

## Native offline planning

```sh
flux plan --manifest-path Cargo.toml -p flux-cli --bin fluxc
```

This command reads manifests and Cargo.lock directly. It never invokes Cargo,
accesses the network, runs build scripts, or loads proc macros. Dependencies must
already exist in `CARGO_HOME` (default `~/.cargo`); `flux fetch --locked`
can populate it. Flux supplies its baseline host triple
and target cfg; Git checks cached checkout revisions. Planning currently targets
the host platform. `--offline` is accepted but planning is always offline.

The separate version 1 `flux-native-offline` plan defaults to
`target/flux/native-plan.json`; use `--plan` to choose another path. It records
locked package identities, checksums, manifest paths, and dependency-first build
units. Host and target features stay separate under resolver 2/3. Optional
dependencies, dependency aliases, workspace inheritance, default features,
`dep:` activation, strong and weak feature forwarding, and target predicates
are supported. Build scripts record both their host compilation domain and the
feature domain of the package they prepare. Proc macros are host units.

The source cache is trusted as a working tree. Registry package checksum
metadata is compared with the lockfile when present; extracted source files
and git working-tree changes are not integrity-checked. Git sources must have
the exact locked commit checked out. Missing or ambiguous sources and stale
lockfile edges fail without fetching or updating Cargo.lock.

Planning does not execute host tools. Use `prepare` or `build` to prepare or
compile the graph without Cargo, as described below.
Alternate registries, source replacement, patch/replace overrides,
workspace member globs, resolver 1, and cross compilation are not supported.
Unsupported source/target overrides in Cargo configuration fail explicitly.

## Native source builds

```sh
flux build --offline
flux build --offline --release
flux build --manifest-path path/to/Cargo.toml -p application --release
```

These commands use native offline planning. `RUSTC` and `CARGO` overrides are
not required; setting them to failing commands is a validation guard against
accidentally invoking those tools. Flux compiles build scripts,
procedural macro hosts and target crates. Macro hosts use the Flux token API
and executable protocol by default. `--macro-host-compiler rustc` explicitly
selects rustc-built macro hosts; there is no automatic fallback. The `--cargo`
adapter retains its rustc host default. Host and target units retain separate
features and `OUT_DIR`s.

Target crates compile in dependency order. Independent libraries run on scoped
worker threads that share immutable builtins and keep per-crate state separate.
`-j N` bounds concurrent crate compilations;
the default is the available CPU count. Libraries become checked `.flib`
artifacts under `target/flux/debug/deps/` or `target/flux/release/deps/`.
Dependents load these artifacts instead of compiling the library's source again.
Final binaries live under `target/flux/debug/` or `target/flux/release/`.
Selected libraries also appear there as `lib<name>.flib`.

Without `-p`, a workspace-root build selects `workspace.default-members`.
When that list is absent, virtual workspaces select all members and package
workspaces select the root package. A member manifest selects that package.
`--workspace` selects all members. Builds include every library and binary in
those packages, skipping binaries whose required features are disabled;
`--bin`, `--bins` and `--lib` select targets explicitly. `default-run` does not
limit a build. Explicit binary paths replace matching automatic targets.
`--release` (or `-r`) selects optimization and release profile defaults; `-O`
remains a compatibility alias. The output root stays separate from Cargo's
artifacts because Flux libraries use `.flib`, not `.rlib`.

`--optimize-build-scripts` uses Keel's balanced IR pipeline to trade compilation
time for faster native build script execution. Shared host libraries keep their usual settings. Their
compilation uses spare slots from the same `-j` budget as other host jobs.

Fresh libraries and executables print `Fresh <crate>` and skip compilation.
Changed units print `Compiling <crate>`. Reuse checks compiler identity, options,
package identity, cfg, dependencies, source and include contents, module lookup
candidates and the compilation environment. Executable records also verify a
streamed BLAKE3 hash of the output; missing, changed or malformed records cause
a rebuild. Library input snapshots and semantic identities retain the existing
Fluxlib hash format. BLAKE3 also names build units, independently of their plan
position. Records are replaced atomically. This follows [quon](https://github.com/hxyulin/quon)'s model of a
build DAG and per-node freshness, while using flux's own checked artifacts and
HIR input trace.

Compiled Flux host executables are reused when their compiler, source graph,
includes, configuration, observed environment and native runtime inputs match.
Generated macro-host wrappers also check the original physical root and exact
wrapper contents. A build script runs again only when its inputs change. Procedural macros
still expand each invocation because they can read arbitrary external state.
When the current expanded crate identity matches a previous checked result,
`Reused <crate> after expansion` skips type checking, MIR and backend work.
Current expansion diagnostics and side effects are retained. Importing or
reexporting an unused macro does not force expansion: only crates with actual
host invocations decline the ordinary physical-input freshness path. Changed
dependency identities still invalidate consumers.

Fast binary builds have an opt-in partition experiment:

```sh
FLUX_BACKEND_UNITS=8 FLUX_BACKEND_CACHE=1 flux build --fast-build -j8
```

`FLUX_BACKEND_UNITS` accepts 1 through 256 and defaults to 1 for these builds.
Native graph builds share `-j` with backend workers;
the binary starts after its dependency jobs finish. Standalone `fluxc` builds
use one backend worker. Library artifacts retain their existing object format.
Partitioning uses the cross-object Rust ABI and can change generated-code
performance.
Private read-only data used by one unit stays with that unit, including private
initializer chains. Editing a literal then replaces its consumer's unit rather
than moving the literal between symbol-hash buckets. Shared data, mutable data
and data without a function consumer retain symbol-hash placement.

`FLUX_BACKEND_CACHE=1` stores one object per unit beside the executable, keyed
by compiler, target and complete unit IR. Each reuse checks the object digest.
Each unit keeps only its latest cached object; edits replace that slot rather
than accumulating previous revisions.
Source functions use separate edit-stable symbol identities; unsupported
identities retain revision-based names and can reduce reuse. Opaque module
assembly and debug context retain one module and decline unit caching.
This cache still runs HIR, type checking, MIR and monomorphization after an
actual source change. It does not provide per-body frontend incrementality.

Native linker requests stay in the artifact graph. Binaries with build-script
linker requests, and all release binaries, lower the whole program from
checked-MIR dependency artifacts. A program of at least 4096 functions then
compiles as 64 units in parallel, and one of at least 512 in release as 128.
`.backend-units`, beside the executables, keeps each unit's object for the next
build and for the other executables that need the same unit. In release, the code
of the executable's own crate has units of its own, in addition to those. Units
copy the small functions they call, so inlining still crosses crates. In
release that is functions of up to 96 instructions, 64 calls deep. A program of
100,000 functions or more copies less, up to 64 instructions and 8 calls deep,
because copies made `fluxc` a third larger.
`FLUX_BACKEND_UNITS` sets the number of units for any program size; 1 restores a
single backend module. A unit keeps each generic instance with the functions
that use it. A unit with more than twice its share of the program's functions
gives its instances to other units instead, so that an edit of one function does
not compile them all. A release program of 100,000 functions or more does not do
that. With `-O`, a unit that holds more than 600,000 IR values splits again by
module.
`FLUX_BACKEND_UNIT_VALUES` sets that limit. Without `-O`, such a program also
keeps `<executable>.lowering-summaries`: the next build lowers only the
instances an edit changed and the definitions of the units that compile.
`FLUX_LOWERING_SUMMARIES=0` turns that off. Other builds retain their separate native dependency
objects. A library or executable object of at least 1024 functions compiles as
16 units, and so does the object of dependency instances an executable needs.
A dependency starts once its dependencies have published their metadata, so
their backends run alongside it; the executable waits for every object. The
executable names its own symbols by its package identity, not its source, and
caches its units, so an edit rebuilds only the units it reaches. A library's
symbols follow its source, so its units are not cached. Each unit copies the
generic and `#[inline]` functions it uses, as rustc's codegen units do. On 25
arm64 benchmark kernels, a clean release build took 3.3 s rather than 5.8 s and
an edit rebuilt in 0.4 s rather than 0.8 s; the kernels ran 4% slower with 7%
more code. `codegen-units` in the Cargo profile bounds the number of units, and
`codegen-units = 1` compiles each crate as one module.

On arm64 macOS, a release link keeps one copy of functions, and of unnamed
constants, that differ only by address. Two such functions then compare equal
as function pointers, which Rust permits; statics keep their own addresses.
Debug and `--fast-build` links do not fold. `strip` in the Cargo profile selects
whether the executable keeps its local symbols: `"symbols"` or `true` removes
them, and `"none"`, `"debuginfo"` or `false` keeps them. Without the setting,
release executables lose them, unlike Cargo's, and debug ones keep them. Set
`strip = "none"`, or pass `-C strip=none` to `fluxc`, to profile a release build
by function name.

Executable freshness re-resolves native libraries and checks their contents,
search precedence, symlink targets, platform runtime and dynamic interfaces.
Records are accepted only when the linker consumed the tracked inputs. A
native-only change rebuilds the final executable while leaving unchanged
checked Rust libraries reusable.

Single-unit executables that link separate dependency objects skip runtime MIR
traversal when a checked object supplies the exact function instance.
An optimized library build on arm64 macOS with staged built-ins and panic=abort
also compiles dependency-generated specializations into a reusable object, for
optimized executables that link separate objects. A
library build publishes this object beside its dependency archive. When one
direct library covers the executable's full dependency graph, that library
prepares the object before the executable compiles. Multiple executables can
reuse it. Other dependency graphs keep one object per executable. Changes to
checked dependencies or compiler identity replace the corresponding object.
Debug builds keep a similar object per executable. It also has the library and
built-in instances that the executable itself reaches, so an edit compiles only
what depends on the executable's crate.
For native-link experiments, `FLUX_EXPERIMENTAL_NATIVE_LINK=cutoff` forces
separate linking with this cutoff, also in release, and `FLUX_EXPERIMENTAL_NATIVE_LINK=separate`
forces separate linking with ordinary MIR traversal.

Build scripts receive package, feature, target cfg, and profile variables, plus
`DEP_*` metadata from direct dependencies with `links` declarations. Both
`cargo:` and `cargo::` output prefixes support cfg, environment, linker search
paths and libraries, and links metadata. Build-script environment names currently
require ASCII. Unknown modern directives and unsupported linker arguments
fail explicitly. Native library and search-path directives reach target linking.
Build scripts receive the `-j` limit in `NUM_JOBS`.

Flux compiles and runs build scripts, reusing their compiled executables and
their output when inputs match. A rustc host unit is reused when its command, its dependencies' fingerprints, and every source
file and environment variable in its rustc dep-info are unchanged; otherwise it
is rebuilt. Independent rustc units run in parallel within the `-j` limit.
Flux checks fresh build scripts and macro hosts one at a time. Once one of
them has to compile or run, the remaining independent host jobs run together
within the `-j` limit, each after the build scripts and macro hosts it reads.
At most a quarter of the jobs, and at least two, compile macro hosts at once,
because each keeps its source graph in memory. In a `flux build` or `flux run`
of one target that has to compile a host, the target crates start beside the
host jobs, which keep their share of the `-j` limit. A crate waits for its own
build script and, if it is a procedural macro, for its host. The target crates
wait for two kinds of build scripts: those of the target's own package, and
those of packages with a `links` key. If another script asks for a native
library after the target crates started, Flux builds them again, because the
library changes how every crate is compiled.
Host tools use optimization level 0. Target builds use dev or release optimization and their
`debug-assertions` setting. Build scripts receive the selected profile through
`PROFILE`, `OPT_LEVEL` and `DEBUG`. Custom profiles, arbitrary profile settings
and rustc wrappers are not interpreted. Paths depend only on the
unit's package, target, features and rustc version, so repeated builds embed the
same build-script output directories. rustc artifacts and their fingerprints live
in `target/flux/native-host/deps/`; each unit's dep-info, build-script output
directory and stdout/stderr live in `target/flux/native-host/<unit>-<hash>/`.
A lock file serializes preparations of one workspace. Preparation writes a separate version 1
`flux-native-prepared` report to `target/flux/native-prepared-plan.json`, or
`--plan`. The report records rustc identity, the native graph, host artifact
paths, generated directories, and parsed script output. It is an audit report,
not a replay input. A failed script stops preparation and includes its output
in the diagnostic.

All 13 build scripts in the current compiler graph have been compiled and run
with Flux on arm64 macOS. A regression resolves, builds and runs a package whose
build script uses a library dependency, generated source, cfg and environment
output while both rustc and Cargo are trapped. `Result::as_deref` is covered by
a runtime comparison with rustc.

The driver never invokes Cargo. Build scripts may invoke their own external
tools; scripts that explicitly call Cargo still require it. Native preparation
retains the planner's source and workspace limits. The standalone `flux package`
driver has a separate macro-host default and supports Flux compilation for dependency-free macro hosts.

### Flux-native procedural macro graphs

```sh
flux build --offline --macro-host-compiler flux
```

This default mode compiles macro hosts and their library dependencies as Flux source
graphs, using the native token API and executable protocol rather than rustc
dylibs. The same mode applies to `prepare`. Dependency aliases, host features,
build-script cfg/environment output and generated includes are retained. Macros
can be imported by target code, host libraries and build scripts. Host library
units remain source inputs; they do not produce rustc `.rlib` files. No automatic
fallback to rustc occurs. This option cannot be combined with `--cargo`.

Build scripts in this mode receive `RUSTC` pointing to `fluxc` and a scoped
`FLUX_COMPILER_PROBE` environment setting. The probe interface accepts native cfg
queries and library metadata compilation with edition, crate-name, cfg, target,
cap-lints and output-directory options. Unsupported options fail. Compile probes
are checked against Flux's libraries and native token API. Within this scoped
probe interface, `--version` reports `rustc 1.85.0 (fluxc <version>)` for build
scripts that parse a Rust release number. The number selects the edition-2024
API baseline; it does not claim language parity with rustc 1.85. Normal compiler
version queries still identify Flux. Rustc artifact formats and unsupported
compiler flags remain unavailable.

The default workspace targets build with Flux-compiled build scripts and
proc-macro hosts, including clap_derive, serde_derive and thiserror-impl:

```sh
flux build --offline --release -j 2
```

This command passed on arm64 macOS without `RUSTC` or `CARGO` overrides.
Its selection matched Cargo's metadata: 13 packages and 17 targets, comprising
13 libraries plus `flux`, `fluxc`, `difftest` and `flux-sourcegen`.
The generated compiler compiled and ran borrowed iterator trait objects,
unaligned `u128` reads and ordered-set queries. The generated source generator
reported that the AST was up to date; `difftest gen 42` matched the Rust bootstrap.
Dependency sources were not patched and no fallback to rustc was enabled.
Native C build tools remain necessary for dependencies such as BLAKE3.
Native-linked builds cache checked dependency MIR and lower the whole program.

Native spans support root-context `resolved_at` while retaining source locations.
Mixed-site contexts and inputs carrying non-root macro_rules hygiene remain
unsupported. The standalone `flux package` route still restricts Flux-compiled
macro hosts to dependency-free crates. This milestone does not establish Cargo
parity, Linux self-hosting or a stage 2 rebuild.
Validation passed all 483 validation targets, workspace Clippy, formatting,
44 runner unit tests and checks of 682 workspace/example source files on arm64
macOS. Local evidence is indexed by `out/workspace-default-build/proof.json`.

### Earlier native-host validation

On arm64 macOS, native preparation has built all 31 host artifacts and run all
13 build-script units for Flux's compiler graph, including five proc macros.
The complete optimized compiler build passed with a failing Cargo trap and
unchanged guarded repository sources. The generated compiler passed help/version
checks and six native comparisons against rustc, then built and ran a separate
proc-macro graph through its own native driver with Cargo blocked.

On x86-64 Linux, the native route built the optimized compiler in 288.6 seconds
from production sources at `1345009`, with a test-only PATH fix allowing Bash
for the system linker wrapper. The graph contained 85 packages and 102 build
units, with 30 host artifacts, 12 build-script units and five proc macros.
Cargo stayed blocked throughout the compiler build. All 5,713 guarded repository
and cached dependency files stayed unchanged through final validation.
The generated compiler passed help/version checks and ten native comparisons
against rustc: pointer array APIs, bootstrap collection APIs, BTreeMap,
x86 intrinsics and x86 crypto intrinsics, each in both output modes. It also
built and ran a separate proc-macro graph through its own native driver with
Cargo blocked. Formatting, workspace Clippy, 43 runner tests, all 476 Linux test
targets and workspace/example source checks passed. Local evidence is indexed
by `out/native-linux-validation/proof.json`.

The native route has not yet been verified through a stage 2 rebuild.

## Cargo-backed source builds

```sh
flux prepare --cargo --manifest-path path/to/Cargo.toml -p application --offline
flux build --cargo --manifest-path path/to/Cargo.toml -p application --offline
flux build --cargo --manifest-path path/to/Cargo.toml -p application --offline --release
```

These commands always use the lockfile. Select one binary with `--bin` if the
package has several. `--features` and `--no-default-features` are forwarded to
Cargo. A virtual workspace requires `-p` unless it has one default member.
The `flux package` driver reads manifests directly without invoking Cargo,
under its smaller, standalone contract.
It can build local macro hosts with direct rustc calls or dependency-free
hosts with `--macro-host-compiler flux`; see
[local macro hosts](../../docs/PACKAGE_DRIVER.md#local-procedural-macro-hosts).
Both host routes implement the same HIR expansion interface. The Cargo-backed
host protocol and lifecycle described here retain their existing behavior.

Cargo resolves the graph, checks the Rust target sources, runs build scripts,
and compiles host proc macros. Flux then compiles original target source roots,
including generated Rust includes, with actual crate editions, feature sets,
build-script cfgs, rustc-env entries, and separate OUT_DIR values. Rustc target
artifacts are never linked into the Flux executable. Cargo check is a preparation
step, not evidence that Flux can compile that graph.

Metadata can retain optional dependency edges mentioned by weak feature
forwarding (`dependency?/feature`) even when Cargo does not build them. The
driver follows an optional edge only when the checked target's enabled features
activate that dependency. A proc macro used by a build script does not activate
an optional target dependency on that macro. Missing required target artifacts
and metadata/target feature differences still fail preparation.

Preparation writes `target/flux/cargo-plan.json`, or `--plan <file>`. Version 2
records source identities and dependency aliases, environments, cfgs, host
proc-macro artifact paths, build-script linker directives, and blockers. The
rustc version is recorded because host macro artifacts depend on its ABI. Cargo
may reuse cached build-script outputs and artifacts; preparation does not force
them to rerun. The plan contains explicit compile-time values and local paths.

With `--timings`, Cargo-backed builds report rustc version discovery, Cargo
metadata, Cargo host preparation, source graph planning and proc-macro catalog
loading. `Cargo preparation elapsed` ends before Flux compiles the target
sources. Proc-macro server discovery is shared within one preparation.

Supported builds select one host binary on arm64 macOS or x86-64 Linux. Function-like,
attribute and derive proc macros execute in the toolchain's separate
`rust-analyzer-proc-macro-srv` process. Cargo/rustc compile the host dylibs; Flux
checks and compiles their expanded target code. Imports, renamed exports, derive
helpers, cfg filtering, source locations, call-site and supported mixed-site
hygiene are retained. Macro-generated exports use the compiled host catalog.
Helper lists come from checked explicit source declarations; generated derives
without recoverable helper metadata reject ambiguous bare attributes before
attribute expansion, including builtin names that could be helpers. Such derives
work without these attributes; cfg, derive and qualified attributes keep their
ordinary handling. Each invocation crate has its own persistent host state.
Macro processes inherit the host environment, receive the invocation crate's
explicit overrides, and run from the workspace root. Flux's process environment
and current directory do not change.

The bridge accepts only the reviewed protocol 6 schema from rustc commit
`58cf8f9c35b355199727627d07ae34a4e2846d67` (1.99.1). Other commits or a missing
server component produce an error. This uses an unstable toolchain protocol,
not a portable Rust proc-macro ABI. Host export/helper declarations must appear
literally in their source root under the active cfg. Profile-dependent host export
declarations (`panic`/`debug_assertions`) are rejected because the helper metadata
reader uses target cfg rather than the host build profile. Generated declarations,
definition-site output hygiene and nested invisible delimiter groups remain
explicit errors. Input tokens retain their macro_rules contexts through span anchors. Macros writing to stdout
corrupt the server's protocol and fail; use stderr for logging. Host failures do
not restart a process with reset state. Expansions have a 60-second deadline,
a 32 MiB response limit, and token/depth limits.

Build-script native linker directives and distinct host/target script or macro
units also require further integration. Those are rejected rather than ignored.
There is no cross-compilation, unit-graph feature reconciliation, Cargo profile
mapping, rustc-compatible library artifact export, or `RUSTC=flux` adapter yet.

Explicit source environments contain common Cargo package/crate variables and
build-script outputs. Arbitrary process variables are not implicitly serialized
or inherited. Direct standalone `fluxc build file.rs` retains process environment
lookup. This avoids leaking unrelated process values into source-graph plans;
projects requiring other `env!` inputs need an explicit input interface extension.

This uses Cargo's documented [metadata and JSON messages](https://doc.rust-lang.org/cargo/reference/external-tools.html)
and [build-script outputs](https://doc.rust-lang.org/cargo/reference/build-scripts.html).
The expansion interface follows Rust’s [procedural-macro token model](https://doc.rust-lang.org/reference/procedural-macros.html).
Run `cargo test -p flux-cli --lib --test proc_macros --test cargo_host` for the
bridge, host lifecycle, real Serde expansion, and native comparisons.

The `registry_bitflags` integration test builds unchanged registry `bitflags`
2.13.2 with its `std` feature through this driver. Its consumer exercises exported
macros, flag operations, iteration, parsing, and formatting, and compares stdout,
stderr, and exit status with rustc in both Flux optimization modes. The test
checks registry source bytes and the consumer lockfile after compilation. The
pinned dev dependency supplies the registry fixture for offline test execution.
Run it with `cargo test -p flux-cli --test registry_bitflags` on arm64 macOS.
This covers the Cargo-backed driver; standalone registry resolution is still
unsupported.
