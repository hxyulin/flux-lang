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

### Reuse of expansions

A host that Flux compiled keeps its replies in `expansions-*` files beside
its executable, and a later build or check answers the same requests from
them without starting the host. Three rules keep a reused reply equal to the
one the host would give.

- Only a host that cannot read anything but its requests records replies.
  When Flux links a host it collects every function its macros can reach and
  lists the functions among them that the operating system provides. A host
  records replies only if all of those work on the process's own memory and
  locks (`malloc`, `memcpy`, `pthread_getspecific`, ...). A macro that can
  reach `open`, `read`, `write`, a clock, `pthread_create` or assembly has a
  host that runs for every request, as before. A host that can read
  environment variables or its working directory (`getenv`, `getcwd`) reuses
  replies only in a process with the same variables and directory. The
  analysis does not look past a function that never returns, because hosts
  abort on a panic. `crates/flux-driver/src/host_purity.rs` holds the lists.
- A reply is stored under a hash of the host executable and of every request
  the host has received since it started, in order. A host may keep state
  between requests, so the same request after a different history is a
  different key. On the first request without a stored reply, Flux starts the
  host, sends it the requests it answered from the store, compares each reply
  with the stored one, and then lets the host answer the rest of the crate.
  A host that gives a different reply the second time fails that build,
  because the replies the crate already used may not agree with its later
  ones. It loses its stored replies and records none until Flux rebuilds it,
  so the next build runs it for every request.
- A request does not say where it is in its file. Source positions are sent
  relative to the lowest one in the request, and hygiene contexts are numbered
  in the order the request uses them, so an edit that moves an invocation
  leaves its request unchanged. `Span::line`, `column`, `file` and
  `local_file` read the real place. The host reports each such read with its
  reply, and nothing more is recorded for that crate's session.

A Flux-built host seeds the `HashMap`s of its main thread from a constant, not
from the system's entropy, so a macro whose output follows a map's iteration
order gives the same output in every process.

`FLUX_NO_EXPANSION_REUSE=1` makes every request run its host.
`FLUX_METADATA_TIMINGS=1` prints, for each host and crate, how many requests
were answered from stored replies, by the host, and sent again to a host that
started late.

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
`codegen-units = 1` compiles each crate as one module. `lto` (`true`, `"fat"` or
`"thin"`) lets the units of an optimized program inline larger functions from
each other: functions of up to 144 instructions, not 96. On 25 benchmark kernels
that made programs about 1% faster and 8% larger, and small packages took 9%
longer to build and 15% longer after an edit. It changes nothing in debug builds
and in programs of 100,000 functions or more. `strip` selects whether an arm64
macOS executable keeps its local symbols; release ones lose them by default.
Other profile settings are not applied.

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

Package builds reuse an unchanged JIT image when its compiler, inputs, and
interpreter path match. The image resolves its native library requests when
it runs.

Build scripts and the macro hosts that Flux compiles are JIT images too. Flux
starts them as `fluxc __jit-exec <image>`. The kernel then executes only
`fluxc`. macOS examines each new file that the kernel executes, also an image
started through its `#!` line, and takes about 250 ms for it the first time.
A script with native link inputs of its own, and every script on other
platforms, is linked to an executable.

`std::env::current_exe()` names the image, so a program can start itself
again. `fluxc build --jit FILE` writes one file's image. `fluxc run --jit FILE`
compiles one file and runs it in the compiler's process without writing an
image; there `current_exe()` names fluxc.
`--compiler-output FILE` sends the compiler's diagnostics to a file so that
stderr holds only the program's.

## Debug build experiments

- `FLUX_EXPERIMENT_SMALL_EXECUTABLE_UNITS=1` uses four backend units when
  an unoptimized, separately linked JIT executable has 512 to 2,047 lowered
  functions. An explicit `codegen-units` or `FLUX_BACKEND_UNITS` takes precedence.
- `FLUX_EXPERIMENT_LIBRARY_UNITS=1` reuses unchanged object files from a
  split debug library while its published interface stays the same.
- With library units enabled, `FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS=1`
  lets debug package libraries keep their native symbol namespace across
  interface edits. Consumers read the namespace from the Fluxlib. The build
  still checks the exact interface and each unit's lowered code before reuse.
- `FLUX_EXPERIMENT_LIBRARY_MONO=1` uses up to four available build workers
  to collect the concrete instances needed by a library with many roots.
- `FLUX_EXPERIMENT_LIBRARY_ROOTS=1` reuses native roots when the library's
  checked interface, dependency archives and local reachability inputs match.
  For a library with only built-in dependencies, the staged suite's payload
  checksum identifies the imported MIR.
- With that root cache enabled, `FLUX_EXPERIMENT_LIBRARY_COLLECTION=1` reuses
  the concrete instances when their collection inputs also match. It keeps one
  collection within an 8 MiB budget and recomputes collections that evaluate
  additional constant instances.
- With collection and checked-build reuse enabled,
  `FLUX_EXPERIMENT_LIBRARY_IR_REUSE=1` retains the lowered library so a
  body edit can replace one function when its calls and data references
  still match. A single-unit build compiles a copy because the backend
  changes its input in place. Flux skips retention above 8,192 functions
  or 1,000,000 IR values. When a split debug library does not retain its
  IR, each backend worker takes ownership of its unit's definitions.
  Units served from the cache need no copies of their definitions.
- With lowered library reuse enabled, `FLUX_EXPERIMENT_REUSE_LIBRARY_ANALYSIS=1`
  retains the reachability and instance fingerprints from a successful build.
  When the checker proves one body changed, Flux compares that body's inputs
  and checks the surrounding context before using those fingerprints.
- `FLUX_EXPERIMENT_BUILD_DEPENDENCIES=1` retains the decoded dependencies
  of one library between daemon rebuilds. This trades memory for less
  dependency loading and decoding.
- With build dependency reuse enabled, `FLUX_EXPERIMENT_CHECKED_DECLARATIONS=1`
  reuses a debug library's resolved source signatures.
  Its declarations, constant inputs, and retained dependency graph must match.
- With build dependency reuse enabled, `FLUX_EXPERIMENT_CHECKED_BUILD=1`
  retains a checked library for edits confined to one private function body.
- `FLUX_EXPERIMENT_RELINK_SYMBOLS=1` reuses the last relink's symbol checks
  for unchanged dependency archives in the daemon. If a dependency's
  defined or required symbols change, Flux checks the whole graph before
  reusing the executable's objects.
- `FLUX_EXPERIMENT_RELINK_OBJECT_RANGES=1` reads the archive framing and
  native objects directly during a relink, skipping the metadata members.
- `FLUX_EXPERIMENT_RELINK_OBJECT_DIGESTS=1` lets the daemon reuse the digest of
  an executable's own object if its file stamp still matches after reading.
- On Unix, `FLUX_EXPERIMENT_JIT_PARALLEL_DIGEST=1` hashes a large package JIT
  image in parallel with writing it. The resulting digest is saved in the
  executable freshness record.
- With parallel JIT hashing enabled on arm64 macOS,
  `FLUX_EXPERIMENT_JIT_CLONE_IMAGE=1` retains a private copy-on-write clone
  of the last large JIT image in the daemon. It pads object payloads to
  4 KiB so small size changes can keep later objects at the same offsets.
  On relink, Flux reuses hashes for ranges whose bytes and offsets match
  and writes changed ranges to a clone. An unchanged build can republish
  a clone after validating its input snapshot and image digest. Each
  published executable contains its objects and can run after the daemon
  exits.
- On arm64 macOS, `FLUX_EXPERIMENT_NATIVE_DEBUG_SPLIT=1` allows daemon
  `--jit` debug rebuilds to prepare a native library for the unchanged
  objects after detecting one isolated function edit. Later edits to that
  function can relink a small native executable against the same library.
  The library must stay beside the executable in the build directory.
  The daemon checks the retained objects, native libraries, and library
  search results before reuse. With projected addition relinking enabled,
  Flux can also reuse the library after adding an unused public function
  when the isolated object is the only native object that changes.
  Unsupported layouts use the JIT image path.
- On arm64 macOS, a separately linked debug executable keeps an object of
  shared instances beside it, in
  `<executable>.dependency-specializations`. A shared instance is a function
  of a library or of the built-ins whose type arguments name nothing of the
  executable's crate. Trait coherence makes it the same in every program with
  the same libraries. Flux lowers the object without loading the executable's
  crate, from a copy of the dependency graph that a second thread loads while
  the executable compiles. Its key covers the libraries' published hashes, the compiler, the
  built-ins and the code generation options, among them the panic strategy. A published hash covers every
  body that another crate can compile, so an edit of a private library
  function leaves the object valid. The executable's freshness record names
  the object's digest, and such an edit links the executable again without
  compiling it. After an edit of the executable Flux compiles the functions
  that depend on the edited crate and links the kept object. An instance that
  the object lacks is compiled with the executable. When more than 256 of them
  repeat, the next build makes a new object. If a link finds a symbol missing,
  for example after an edit calls a library function whose instances no earlier
  link reached, Flux builds the object again.
  `FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS=0` compiles everything with the
  executable.
- A library in the workspace leaves the shared instances out of its own object
  in such a build, so an edit compiles only the functions and instances that
  name its crate. Packages from a registry or a Git repository still define the
  instances they use, for all their dependents. The Fluxlib manifest records
  which packages those are. A package with a path dependency is not one of them.
- If a program uses a library in the workspace, its kept object has two parts.
  The registry part holds the instances that name only packages from a registry
  or Git and the built-ins. Its key covers the crate hashes of those packages.
  The other part holds the rest. After an edit that changes the published hash
  of a library in the workspace, Flux takes the registry part from the old
  object and compiles what it lacks. When that is more than 256 instances of
  its own kind, Flux compiles the registry part again. The part also names the
  package functions whose calls Flux followed to find its instances. It has
  everything those functions need, so the next build does not follow them again.
- `FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS=1` selects an earlier form that keeps
  only the instances the libraries' objects need. Options below that ask for
  debug specializations refer to it. The first build prepares the cache, which
  can take longer and use more memory. For large graphs Flux can discover which
  instances a link needs. It excludes libraries used only by the executable
  from this pass if they supply native code and have no outstanding instances.
  The executable still checks their interfaces and links their current code.
  When the remaining graph, compiler, built-ins and code generation options
  match, Flux can link a changed caller against the verified cached object.
  Split debug builds keep the objects in one archive. Each unit has a
  separate compiler and IR key and a digest of its archive member. A change
  to the graph can reuse a member only if both checks pass.
  If the link fails, Flux discovers the required instances again and rebuilds
  the object. Executable-local closure names use the closure's position among
  closures in its function, so adding an earlier argument does not rename
  generic instances that use the closure.
- For daemon debug libraries using `FLUX_EXPERIMENT_LIBRARY_ROOTS=1`,
  `FLUX_EXPERIMENT_DIRECT_BUILTIN_ROOTS=1` records concrete generic
  built-ins referenced by the library's own code and data. The final
  collector follows nested calls through the checked built-in bodies.
  Explicit link names, instances without type arguments and requirements
  outside the built-in suite keep their existing records.
- With deferred native closures, `FLUX_EXPERIMENT_REUSE_SPECIALIZATION_GRAPH=1`
  lets the daemon start specialization from its retained native graph.
  All ordered metadata checksums, including native object digests, must
  match the graph used for lowering. Flux rebuilds the trait lookup tables
  and decodes additional bodies in a temporary copy. If specialization
  omits a library, the full graph cannot serve that request.
- With native debug specializations enabled,
  `FLUX_EXPERIMENT_UNREAD_SPECIALIZATIONS=1` can reuse the compiled instances
  even when every library contributes to the specialization graph. The last
  library must be used only by the executable. Flux records whether the
  compiler read any of its indexed function bodies while generating the
  instances. If all stayed unread, a body edit can reuse the instances when
  the interface, requested instances, native symbols, relocations and earlier
  archives still match. The linker uses the edited library's current object.
  A callback that makes the compiler read a body prevents this reuse.
- Package builds read the closure MIR of a dependency when checking or code
  generation reaches it. `FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES=0` reads all of
  it while loading. With native debug specializations enabled, the value `1`
  also lets an executable continue the graph that its package library loaded.
- After an edit of a library, a debug executable starts from the dependency
  graph that the library loaded, if the archives of that graph come first in the
  executable's own. Of the libraries whose dependencies are all fresh, Flux
  picks the one that loads the most.
- The daemon keeps the dependency graph of the last debug executable that it
  built with kept shared instances. The next build of an executable whose
  dependency archives all have the same checksums starts from that graph.
  `FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES=1` does the same for the earlier
  form, for separate native builds that have a matching demand specialization
  cache entry. A graph can contain up to 320 MiB of encoded metadata. Each
  build verifies the current native archives before linking. The daemon can
  reuse a verified specialization entry of up to 96 MiB while its file stamp
  and graph key match.
- The daemon decodes the built-in suite for a compilation only if no retained
  graph matches its dependencies. `FLUX_EXPERIMENT_LAZY_DEPENDENCY_PREFIX=0`
  always decodes it.
- Three settings let the daemon trust the file stamps of managed archives that
  last changed at least two seconds ago, where a build otherwise reads each
  archive again. They save 3 to 6 ms per edit of a debug executable.
  `FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES=1` reads an archive's metadata and
  native objects separately. `FLUX_EXPERIMENT_NATIVE_OBJECT_CACHE=1` keeps up
  to 128 MiB of verified native object bytes while their file stamps and
  expected checksums match. `FLUX_EXPERIMENT_FILE_BACKED_MIR=1` can keep large
  deferred MIR sections in their archives and check their digests when read.
  A native build can use the cached index of a managed archive while the
  settled file stamp matches. Flux verifies the object bytes it uses. Even small
  archives can skip metadata reads on a cache hit. If the compiler later
  needs that metadata, it checks the bytes against the original digest.
  For a checked graph, Flux can read just the encoded instance requirements
  from each deferred archive. The open file's stamp must match the settled
  stamp before and after the read. Flux checks those bytes against a digest
  recorded during metadata validation and resolves the instances in the
  current graph. Any mismatch requires full metadata verification.
- With native build dependency reuse enabled,
  `FLUX_EXPERIMENT_NATIVE_ORDINALS=1` reuses definition path ordinals from
  the shared dependency tables. A debug library or isolated entry rebuild
  can reuse the built-in suite's numbering when an imported crate changes.
  Flux checks that the immutable tables share storage, computes the remaining
  ordinals and resolves native call targets on each build.
- With native build dependency reuse enabled,
  `FLUX_EXPERIMENT_CHECKED_EXECUTABLE=1` lets the daemon recheck an edited
  private executable function against the previous debug build's declarations
  and MIR. If the edit preserves the inputs to native reachability and
  monomorphization, Flux can also reuse the lowered executable and backend
  unit placement while the dependency and specialization objects match.
  When the native dependency graph matches, Flux tries the in-memory build
  before reading check archives. A miss still validates the checked artifact
  and its dependencies before using it.
  For a same-width edit to a decimal literal in a runtime argument, Flux can
  replace the call operand or one operand of a checked arithmetic expression
  in the previous MIR. The new HIR must differ at just that literal.
  A build that reads the daemon's warning-free check archive can retain
  that MIR for the next argument edit when it also retains the native roots.
  The archive lacks the initial signatures and per-body inference results
  needed for a general body edit. Those edits still run the source checker.
  Flux retains split executable code for up to
  16,384 functions and one million IR values.
- `FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT=1` lets a debug executable give
  an edited function a separate unit. For a large executable, Flux can
  reserve one of the requested units for the Rust entry function. Changing
  a call in `main` then leaves the units containing its generic callees
  available for reuse. A retained placement records the requested count so
  that a subsequent edit can reuse that split. When native root splitting
  is enabled and no function already has a dedicated unit, Flux can move
  the edited function out of even a small shared unit. This keeps unrelated
  imports out of the link between that unit and the stable library.
- On arm64 macOS, `FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT=1` lets a daemon build
  with native debug specializations reuse a library when one root codegen
  unit changes and the other objects stay the same. If the daemon retains
  the executable's native roots, it can split even a small executable so a
  local edit avoids relinking large dependencies. A single requested codegen
  unit still disables splitting. The edited unit must
  contain private Rust text definitions and retain its link interface. Flux
  normally falls back to a full link when the layout changes or native
  inputs fail validation. Keep the library beside the executable.
- With native root splitting and edit isolation enabled,
  `FLUX_EXPERIMENT_EARLY_ROOT_SPLIT=1` lets the daemon use the last checked
  edit to place the function in its own unit on the first rebuild. Flux
  still checks and compiles changed code. It can prepare a new library
  from the current objects when the previous link's public exports remain
  valid, the root definitions are private apart from the entry point, and
  all other objects match. It never reuses a library across layouts.
  For a checked body edit, Flux can place small private generic instances
  with their sole caller. If the bridge symbol, native signature and
  dependency revisions still match, a new direct call can also use up to
  eight unique private specializations from the verified archive. Flux
  follows branch relocations and checks the linked image before publication.
  Data references, competing definitions and incomplete proofs require a
  fresh library or a full link. When only the checked function changes,
  Flux also remembers one previous library for the same bridge. It checks
  the library and all its inputs again before switching back to it.
  A later library build can skip one discovery
  link if every settled input and missing search candidate still matches
  before and after linking.
  With native dependency reuse enabled, the first link can also retain
  the checked graph after matching its metadata and native requirements.
  Flux can keep up to 96 MiB of specialization data from that link. Until
  it verifies a settled file stamp, each hit requires an exact byte match
  against the open file.
- On arm64 macOS, `FLUX_EXPERIMENT_STREAM_NATIVE_LINK=1` links and signs
  native executables in a temporary file. Flux publishes the executable
  atomically after the link succeeds.
- With isolated addition checking enabled, `FLUX_EXPERIMENT_ADDITION_RELINK=1`
  can reuse a debug executable after a check proves that a new function in
  its root module is unreachable. The build verifies the executable's prior
  sources, dependency artifacts, and native inputs before updating its
  freshness record. Later additions can reuse the dependency proof while the
  requests, library sources, and artifacts still match. The daemon releases
  the proof when it replaces the checked graph. Later isolated checks can
  reuse the checked declarations while their text and source positions match
  and edited code leaves their names unused.
- `FLUX_EXPERIMENT_PIPELINE_ENCODING=1` carries encoded HIR, signatures
  and MIR from a pipelined library's metadata-only archive into its final
  linkable archive. It writes the final members directly to the temporary
  output file before publishing the archive.
- `FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES=1` lets a daemon debug build
  reuse signatures and MIR from a prior check when the library has no native
  archive. Adding `FLUX_EXPERIMENT_PROMOTE_EDITED_LIBRARIES=1` lets the same
  checks apply when a native archive exists for an older revision of the
  library. With debug specializations enabled, Flux can also reuse a checked
  executable, including after the library freshness check finds all
  dependencies current. A warm native dependency graph can supply the
  link inputs while the check supplies local signatures and MIR. Flux
  verifies the source inputs, configuration, dependency slots, semantic records and lowered
  declarations. Missing or stale check records trigger compilation from
  source. With native build dependency reuse enabled, Flux can fork the
  checked dependency graph and read the current native objects and their
  required instances without decoding the dependency MIR again.
- With pipeline encoding and interface reuse enabled,
  `FLUX_EXPERIMENT_OVERLAP_STABLE_METADATA=1` can encode final metadata on
  one reserved worker while the backend emits one or more objects. It publishes
  one linkable archive once both are ready. An interface change uses early
  metadata publication.
- With pipeline encoding enabled, `FLUX_EXPERIMENT_STREAM_LIBRARY_ARCHIVE=1`
  writes the metadata sections and native objects straight from their
  existing buffers. It preserves the archive bytes and atomic publication.
- With pipelined metadata and checked-build reuse enabled,
  `FLUX_EXPERIMENT_MIR_GROUPS=1` keeps up to 8 MiB of encoded MIR for
  the last checked library. An isolated edit can copy groups whose
  functions and source ranges still match.
- `FLUX_EXPERIMENT_SMALL_MIR_CHUNKS=1` writes indexed MIR in groups of 16
  functions. Lazy imports can read fewer neighboring bodies with each
  lookup. The reader supports both 16- and 64-function groups.
- `FLUX_EXPERIMENT_MONO_DROP_CACHE=1` lets each monomorphization worker
  retain a bounded list of destructor calls for concrete types it visits.
- `FLUX_EXPERIMENT_PARALLEL_LINKED_MONO=1` lets separately linked debug
  executables, including partitioned JIT builds, scan instances with up
  to four reserved workers. The collector checks any native symbols and
  merges results in queue order.
- `FLUX_EXPERIMENT_MOVE_EXECUTABLE_UNITS=1` moves lowered definitions into
  the native-linked debug executable units that need compilation. Units
  keep the same symbols, cache keys, and copies for inlining.
- With checked-build reuse and pipeline encoding enabled,
  `FLUX_EXPERIMENT_OBJECT_REQUIREMENTS=1` keeps up to 8 MiB of native object
  requirements for one library. Reuse requires the same item mapping and
  the same ordered list of concrete instances.
- With checked-build reuse enabled, `FLUX_EXPERIMENT_LIBRARY_INTERFACE_REUSE=1`
  keeps the published interface hash after a private body edit if the body is
  absent from the interface and its closure MIR, function summary, and source
  locations still match.
- With interface reuse enabled, `FLUX_EXPERIMENT_RELOCATED_INTERFACE=1`
  tracks the source positions in the interface hash. A private edit can keep
  the hash when it moves only positions the interface never encoded.
- With lowered library reuse enabled, `FLUX_EXPERIMENT_LIBRARY_NATIVE_REUSE=1`
  rechecks C ABI call sites in the edited function when the collected instances
  still match. It shares symbol lookups during lowering and retains up to 1 MiB
  of definition ordinals for the next edit.
- With lowered library and backend unit reuse enabled,
  `FLUX_EXPERIMENT_ISOLATE_EDITED_FUNCTION=1` can move one edited function
  out of a large unit. This first edit changes the original unit and adds
  a unit for the function. Later edits to that function can rebuild its
  unit alone.

### Measuring edits

On arm64 macOS, the offline suite needs Rayon 1.12.0, futures-util 0.3.34
and their dependencies in the local Cargo cache.

```sh
cargo build --release -p flux-cli --bins
target/release/fluxc build-builtins
python3 scripts/bench_debug_edits.py --samples 7 > results.json
```

The script runs Cargo and a warm Flux daemon in separate workspaces with
debug information disabled and `panic = "abort"`. It enables the experiments
listed in the script. Each sample checks, builds, and runs the same consumer
with both tools. Build times exclude the preceding check. The edits affect a
local dependency and its caller. Results separate unchanged files, a body
edit in the dependency, an unused API change, a used return type change,
and a new argument with a matching caller edit. Caller-only edits change
either a decimal argument or an arithmetic expression. The suite compares
program output and checks that both tools diagnose a stale call, a type
error and an out-of-range argument.

Pass `--arena` to run the same edits on a temporary copy of `flux-arena`.
The script adds a public function that allocates a value in an arena.
Both the executable and a second public function call it. This exercises
public body edits without changing the function's signature.

Pass `--bridge` to generate three local crates without any registry
dependencies. The executable calls a function whose argument list changes.
An intermediate library reads an array from another function in the same
dependency. This workload enables independent library, archive and
specialization reuse. After timing the edits, the script adds one more
argument and records whether the intermediate library reused its archive
in `archive_probe` for both check and build.

Pass `--baseline-compiler <dir>` to include a second Flux build in the same
run. The directory must contain `flux`, `fluxc` and its matching
`flux-builtins.flib`. Each version gets its own daemon and workspace.
The script compares all three outputs. For each edit kind, it shuffles the
six possible tool orders and uses each once before repeating any. Use
`--samples 12` for two complete rounds with the baseline compiler.

## Checks before a build

A request checks what earlier requests left in `target/flux` before it starts
a compiler job. These checks read files by content. With more than one job
they run side by side; `-j 1` keeps them on one thread.

- The package plan is kept in `target/flux/plans`. The record holds hashes of
  the manifests, the lock file, the configuration files and the directory
  listings that the planner read, and the paths that were missing. A request
  takes the plan if all of them match and if its options, directory,
  environment and compiler are the same. It plans again otherwise. A plan is
  recorded only if its inputs last changed two seconds before planning began,
  so a file cannot change again with the same stamp while Flux reads it.
- Build scripts and macro hosts whose prerequisites are ready are checked
  together. Flux accepts the ones before the first that has to run. It checks
  the others again in the ordinary order, because a running script can change
  their inputs.
- A build script or macro host with 1,024 functions or more is split into 16
  backend units, which compile on the idle job slots. The job count does not
  change the host.
- Libraries are checked together when the package has an executable from an
  earlier build. A library skips the scheduler if its own sources and archive
  and those of all its dependencies are current.
- A hash, or a verified archive, is kept for later requests only under the
  stamp of a file that had not changed for two seconds. A request right after
  a build finds no such file and reads each output once. It keeps the result
  until it ends if the file last changed 20 ms or more before the request
  began, so that any later write gives the file another stamp. It keeps
  nothing for a file whose change time has no fraction of a second, and starts
  over when a build script runs.
- Flux checks a macro host before and after each expansion. For a host that
  changed less than two seconds ago, it compares the whole file with the bytes
  that it hashed before, because that is faster than another hash. It keeps
  the bytes of up to eight hosts in memory.
- The macOS SDK and the native libraries of a link are resolved once for each
  request. Code that can change them, such as a build script, ends that
  observation. A link reads the files again before its executable is recorded.
- A request notes which hosts, libraries and executables it compared with
  their records, in a list beside the plan record for each profile. The next
  request reads those records and hashes the files that they name on up to six
  threads while it plans. This decides nothing. Each check still looks at its
  files, and takes a hash only for a file with the size, times and inode
  under which it was read. The daemon reads only the outputs that its earlier
  requests could not keep.
- If one of these hashes differs from its record, a crate is going to compile.
  With at least four jobs, Flux then starts two things its compiler job begins
  with: it decodes the built-in libraries, and it reads and verifies the
  dependency archives, up to 128 MiB of them. The job takes an archive only if
  the file still has the stamp under which it was read, and reads it otherwise.
  In a clean build it decodes the built-in libraries at once, with the threads
  of all jobs, because the first crates all need them.
- Once the request knows its crates, it loads the dependencies of the first
  edited one while it still checks the others. The compiler job resolves these
  dependencies itself. It takes the loaded graph only if the graph was made of
  archives with the same checksums, in the same order, and loads them
  otherwise.
- Flux asks `xcrun` for the SDK of the selected Command Line Tools once and
  keeps a hash in `target/flux/sdk`. The hash covers what `xcrun` derives its
  answer from: the selection links, the `xcrun` and `xcode-select` programs,
  the SDK aliases, and the settings files of every installed SDK. A request
  computes it from the files again and asks `xcrun` if it differs. With
  `SDKROOT`, `DEVELOPER_DIR` or another override, or another `xcrun` on
  `PATH`, Flux always asks.
- `flux build` writes `native-prepared-plan.json` beside the build and leaves
  the file alone if its contents would stay the same.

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
A build checks what it compiles, so a library without a checked artifact uses
the archive of an earlier build. Flux applies the freshness rules of the build
to it, and takes it only if every dependency of the library uses the build's
archive too. The first check after a build therefore checks only the crates
that changed since. A library gets its own checked artifact once its source is
edited, and then keeps using it.
A checked binary or test records its result in
`target/flux/<profile>/check-<panic strategy>-<target>`. A library whose
interface is unchanged leaves its dependents fresh, as in builds. A checked
library's interface leaves out the closures of ordinary function bodies,
because its dependents generate no code, and the items that its dependents
cannot reach. `--timings` prints the planning and
per-crate phases, as for `flux build`.

## Build daemon

`flux daemon` starts a compiler process that runs `flux build`, `flux check`,
`flux run` and `flux test` for other shells and keeps what it lowered between
builds. By default it names the socket after the `fluxc` executable and puts it
in a private directory under `XDG_RUNTIME_DIR` when that path is absolute.
Otherwise it uses a private directory under the system temporary directory.
Set `FLUX_DAEMON_SOCKET` to choose an explicit socket path.
The client and daemon verify each other before the client sends its standard
streams, arguments, environment and working directory. If the daemon is
unavailable or declines a request, the command runs locally.
`FLUX_DAEMON=0` skips the daemon. The daemon sends the binary that `flux run`
starts and the harnesses that `flux test` starts back to the client, so a
long-running program neither holds the daemon nor misses the client's signals.
Doctest examples still run in the daemon.

The daemon serves only clients whose environment equals its own, apart from
shell and terminal session variables, because build scripts and `env!` read
the environment; other clients build by themselves and print a note. It runs
one build at a time and stops when `fluxc` or its staged built-in libraries
change on disk. Interrupting a client does not stop a build already running in
the daemon.

Between requests the daemon polls the Rust sources and manifests of the local
packages its last build planned, and the lockfile. It checks for changes every
150 ms while idle and confirms a save after 30 ms of stability. It then runs
the last build or check again with its output discarded. The next
`flux build` or `flux check` runs its freshness checks and prints its own
output. Incoming requests wake the daemon immediately between polls. A request
that arrives during a background build waits for it. `flux daemon --no-watch`
turns off background checking and building.

Unoptimized whole programs, which are executables with native link requests,
keep a summary of each lowered instance when they compile in units. After an
edit in some crate, a build lowers that crate's functions and the definitions
of the units that compile, with or without the daemon. Items that the edit adds
or removes do not matter to the other crates' instances: a library's artifact
names each of its items by its path and hashes what compiled code reads of it,
so a build can tell that the others only moved. If the edit changes an item,
such as a signature or a struct, or adds an `impl` block to an old type, the
build also lowers the instances whose type arguments name the crate. If
dependents can reach that item, it lowers those of the dependents too. The daemon keeps the summaries in
memory; other builds keep them in `<executable>.lowering-summaries`. They
include what each instance uses, so such a build also finds the program's
instances without reading the bodies that did not change.
`FLUX_LOWERING_SUMMARIES=0` lowers every instance and keeps no summaries.
`FLUX_LOWERING_SUMMARIES=verify` also scans every instance and lowers every
summarized definition, and compares both with what the last build kept.

Release executables that one build compiles beside each other lower the
instances they have in common once. `FLUX_SHARED_LOWERING=0` lowers them in each
executable, and `FLUX_SHARED_LOWERING=verify` also compares the results.

Between requests the daemon also keeps what it read from files that have not
changed for two seconds: source and executable hashes, artifact identities and
freshness records. Each entry is reused only while the file's device, inode,
size, and modification and change times stay the same.

The same rule covers what the daemon remembers about a whole request. It keeps
the last package plan, the last check of each build script and macro host, the
libraries that the last build found fresh and the last scan for abandoned
staging directories. A request compares the stamps of the files and
directories behind each of them, the environment and the command. A plan also
keeps canonical paths and missing paths. If any of them differ, Flux runs the
ordinary check. With at least eight jobs, the daemon checks the hosts while it
checks the plan. It holds the workspace lock meanwhile and drops the result if
the plan has changed.

The daemon uses the SDK record of [the checks before a build](#checks-before-a-build)
too. It computes the hash for each request and still resolves the libraries of
each link.

With staged built-in libraries, the daemon also retains one decoded dependency
graph for checks, up to 320 MiB of encoded dependency metadata. Each check
verifies the current artifacts and reuses the graph only when their exact
checksums and load order match. Source crates extend their own item and
signature tables while borrowing the checked dependency MIR. The graph retains
references from that MIR and resolves their trait call targets with the current
source crate's implementations. It also retains procedural macro descriptors
and verifies and restores the hosts for each compilation.

The checker resolves trait paths for source declarations only. It can share
the imported impl index when the source adds no impls. In that case the
source modules append their own trait scopes to a shared table of dependency
scopes. New impls or a missing index trigger a rebuild of both tables.

The daemon also retains function inference and checked MIR from its last
successful crate check. It reuses inference for ordinary functions with
unchanged lowered bodies and source positions when declarations, resolved
signatures, and dependency checksums match. Eligible functions without
promoted constants also reuse MIR and borrow checking. A build
of the same crate can use those results when its compiler inputs match.
Checks continue to evaluate constants, check declarations, and publish
metadata. Pass `--timings` to see how many functions reused each result.

For daemon experiments, set these variables on both the daemon and its
clients:

- `FLUX_EXPERIMENT_WARM_PARSE=1` reuses physical-file syntax trees when
  the edition and source bytes match. The cache budgets 32 MiB for source
  text and the primary token and node arrays. This excludes lazy indexes
  and trees still held by active compilations after eviction.
- `FLUX_EXPERIMENT_FRONT_END_KEYS=1` lets checks and builds match checked
  function results across dependency artifacts that carry identical
  semantic sections and have the same dependency graph.
- `FLUX_EXPERIMENT_CHECK_PREFIX_CACHE=1` loads larger dependency trees first
  without changing the order of direct import slots. On a warm executable
  check with deferred MIR, the daemon keeps one decoded graph up to the last
  archive. It can append a changed last archive if every earlier checksum,
  the built-ins and the panic strategy still match. The cache admits graphs
  with at most 32 MiB of encoded metadata.
- `FLUX_EXPERIMENT_REUSE_CHECK_PREFIX=1` shares decoded dependencies
  within one warm daemon check. When a binary imports the same crates
  as its package library in the same order, then adds that library last,
  Flux can extend the library's dependency graph. The ordered archive
  checksums and panic strategy must match. The graph expires at the end
  of the request.
- `FLUX_EXPERIMENT_REUSE_NATIVE_PREFIX=1` applies the same rule within
  a debug daemon build. It requires a release compiler, staged built-ins,
  debug specializations, `FLUX_EXPERIMENT_BUILD_DEPENDENCIES=1` and
  `FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES=1`. The package library and
  binary defer the same MIR records. The binary reads all linker inputs
  from its own verified archives. If the library used early metadata
  whose checksum differs from the final archive, the binary loads its
  dependencies normally. On a first build with a checked executable
  available for promotion, Flux skips the extra copy of the imports.
- On Apple platforms Flux writes an archive, issues `F_BARRIERFSYNC` and then
  renames the file. A power loss can undo the rename, but it cannot keep the
  new name or a freshness record and lose the contents. On other platforms,
  and on file systems without the barrier, Flux waits for a full sync.
- On macOS, `FLUX_EXPERIMENT_SYNC_CHECK_CACHE=1` uses ordinary file sync
  before atomically replacing each regenerable package check archive.
  This skips the barrier per crate. A power loss may require
  rebuilding these caches. Build outputs keep their usual sync policy.
- With debug specializations enabled, `FLUX_EXPERIMENT_SINGLE_PROBE=1` saves
  the probe object even when the executable fits in one backend unit.
  The next build can reuse the object if the source, interfaces and native
  symbol inputs match. It checks the object digest before linking.
- With debug specializations and an isolated native entry enabled,
  `FLUX_EXPERIMENT_ENTRY_PROBE=1` can rebuild just the Rust entry unit
  after a used public function changes in the last independent library.
  That library must contain only ordinary functions in one file. The
  daemon checks the earlier archives, the executable's signatures, its
  other bodies (including closures), and the concrete calls from the
  entry. References to the library from retained bodies prevent reuse.
  The daemon keeps one set of object paths and hashes. It verifies each
  object and requires a successful link with the existing dependency
  specializations. A miss runs the full probe.
- On arm64 macOS, `FLUX_EXPERIMENT_ENTRY_LINK=1` combines entry probes
  with native root splitting, library units and stable library symbols.
  A used API edit can link the new entry and one changed object from the
  final dependency together. The first link prepares a shared library for
  the remaining objects. Reuse requires unchanged object digests outside
  the pair and the same link interface. A reference from a retained object
  to a definition in the changed dependency object prevents the split.
- `FLUX_EXPERIMENT_UNUSED_EXPORTS=1`
  can skip an executable after one public function changes in a direct
  dependency. The library must consist of ordinary functions in one file.
  The edited name must stay the same and appear nowhere else in the library
  or the executable's source and expanded code. Flux checks the library
  and runs native code generation for builds. It leaves the published
  archive in place until a request needs the new version. Checks and builds
  keep separate evidence and revalidate the executable's inputs each time.
- `FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES=1` lets a daemon reuse an
  intermediate debug library across a change to a public function in a
  dependency. Native builds also need library units and stable library
  symbols. The producer still compiles normally. The changed function must
  be the last item in its root file, keep its name and use only simple
  integer parameters, literals or additions. No other producer source
  may use its name.

  The daemon tracks the old and new dependency identities for one request.
  During a check, a consumer that still names a replaced interface at a
  current dependency path can skip the initial freshness scan. Flux still
  validates the current graph before accepting any result.
  It collects and lowers the consumer source, including macro expansions.
  It checks the old configuration, ordered dependency slots, source hash
  and encoded HIR. The changed name must be absent from the consumer's HIR,
  including imports and reexports. A match reuses checked signatures, MIR
  and any verified native objects. Flux writes the archive with current
  dependency identities and freshness records. Executables still use the
  ordinary check and link paths.
- `FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES=1` lets independent libraries
  skip loading dependency IR and rebuilding their HIR. The daemon keeps
  the local source and interface digests for up to 1,024 library revisions.
  If the previous interface and content hashes have no recorded digests,
  the daemon skips the reuse attempt before reading the full archive.
  It verifies the old configuration, source snapshot, dependency slots,
  archive and digests before binding them to the current dependencies.
  A hit replaces the manifest and freshness records and recomputes the
  metadata checksum. The compiler still checks the producer and executable.
  The HIR, signatures, function summaries and MIR stay byte-identical.
  Flux can carry their combined digest over to the new metadata checksum.
  The writer updates a private archive buffer in place. Within one request,
  Flux keeps up to 32 MiB of these buffers for downstream freshness checks.
  It compares every byte with the file before reusing the decoded records.
  A different file goes through normal validation.
  For libraries that ran procedural macros, Flux also verifies the original
  expansion record and the exact metadata checksums of all unchanged
  dependencies, including the macro hosts. The archived HIR must contain
  no reference to the edited name, even in generated code. Flux writes the
  new expansion record from the same dependency graph it validated.
  A host that cannot report its inputs, a tracked macro input or an input
  first observed while lowering bodies requires ordinary compilation.
- With independent libraries and native debug specializations enabled,
  `FLUX_EXPERIMENT_INDEPENDENT_SPECIALIZATIONS=1` can skip lowering and
  compiling the dependency specializations after the same kind of edit.
  The daemon compares the producer's signatures and MIR with the edited
  function omitted. Any reference to that function from another row
  prevents reuse. Intermediate libraries must keep the same semantic
  sections and native objects. Every library must keep its instance
  requests and native namespace.

  The daemon verifies the previous ordered graph, the definitions available
  to lowering and the specialization payload. It rejects the payload if
  the edited name appears in the objects. It keeps one lowering record
  and at most 256 producer revisions.

  On Apple silicon, a previous successful direct link lets Flux try the
  verified payload with a freshly compiled caller. The caller must have
  the same symbol bindings and references per function, with no weak
  imports. Flux checks the data sections and which functions own the unwind
  records. The native libraries must match the recorded inputs. A failed
  link or a mismatch runs the usual discovery probe. Flux then compares
  the live imports with the original selection before reusing the payload.
  If native files change during a successful link, Flux keeps the executable
  and discards its freshness record.
- `FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES=1` reserves the daemon's
  dependency snapshot for the first eligible stale package with an existing
  output when the root also has an output. Its dependent crates can reuse
  an exact match without replacing the snapshot. When the executable's
  source and dependency interfaces still match its previous probe, the
  daemon can keep the body cache for the edited library too.
  When a library takes this slot, an executable check eligible for native
  promotion can save its imports in the native graph slot. This replaces the
  previous native graph. A later check can reuse those imports if all ordered
  checksums match. A build must also match the checked and native semantic
  sections and attach the current objects and instance requirements before
  using those imports for the link.
- `FLUX_EXPERIMENT_COLD_CHECK_RETENTION=1` limits what a daemon saves during
  the first check of a target. It keeps the target's state for the next edit
  and saves dependency snapshots for intermediate jobs that share the same
  ordered direct dependencies. Snapshot reuse still checks the complete
  dependency graph.
- `FLUX_EXPERIMENT_BODY_DELTA=1` can check one edited private function
  against the last successful check's declarations, types and constants.
  With `FLUX_EXPERIMENT_PUBLIC_BODY_CHECK=1`, it also accepts edits to
  ordinary public free functions with fixed signatures. Generic, inline,
  async and const functions still use the regular path. Flux checks the
  public function's new body, including inference and borrow checking.
  In a private function, a same-width edit to an unsuffixed decimal
  argument can reuse the check even if the caller contains macros.
  The old MIR must pass the literal directly to a non-const free function,
  or pass the result of adding, subtracting or multiplying two such literals.
  Flux matches the source operation to the temporary used by the call and
  checks the arithmetic again. The new literal and the result must fit the
  original integer type. Macro inputs still require expansion.
  Other body edits can grow or shrink. Edits that could move an observed macro
  location or a constant body that can read its location use the full checker.
  Edits to bodies compiled in multiple module scopes also use the full checker.
  All other crates in the request must be fresh. Uncertain edits and failures
  go through the full checker. A successful body check leaves the archive
  from the last full check in place. A build or a check that needs updated
  metadata still compiles the current source.
- `FLUX_EXPERIMENT_DEBUG_MACRO_HOSTS=1` skips the size optimization passes
  for Flux procedural macro hosts when `FLUX_EXPERIMENT_COMPACT_DEBUG=1`.
  Host executables can grow. Build scripts and target code keep their
  selected optimization settings. Changing the host setting invalidates
  its cached executable.
- With isolated body checking enabled, `FLUX_EXPERIMENT_CHECK_GRAPH=1`
  retains the last validated check graph. Each request revalidates the
  other crates' source inputs and archive stamps. If one has changed,
  Flux runs full graph validation again.
- With isolated addition checking enabled,
  `FLUX_EXPERIMENT_CHECK_NAME_FILTER=1` indexes authenticated HIR in the
  background for the retained graph. Missing byte sequences can prove
  that a new name is absent. Flux revalidates the graph and scans the
  archives when the index cannot prove absence.

The isolated body and new-function experiments run with
`cargo test -p flux-mir --test body_edit_probe -- --ignored --nocapture`.
The probe compares each result with a fresh check. It measures the
compiler work for its restricted edit shapes, outside the daemon request.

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
