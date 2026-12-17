# Fluxlib separate compilation

Status: implementation in progress on `feat/flib`. `fluxc build --crate-type lib`
writes checked metadata and one native object. `--metadata-only` omits the object.
`fluxc build --extern alias=path.flib` compiles against decoded dependencies without
reading their sources. Package builds write libraries under `target/flux/deps`
and reuse exact input snapshots. `flux package build --lib` writes the root
library there too. Proc-macro exports retain checked host descriptors and use
the existing expansion protocol after loading. Trusted built-in persistence is
the remaining gate; the source-graph path remains the comparison baseline.

A `.flib` (Fluxlib) contains one checked Flux crate. Loading it supplies the
semantic information needed by downstream crates without parsing, lowering or
type-checking the dependency again. This is a private Flux format. It provides
no rustc metadata, Rust ABI or artifact interoperability.

## Container and wire format

Use a regular `ar` archive, with short member names and deterministic headers
(zero timestamps and owner IDs, fixed modes). Do not use thin archives or
external member paths. Initially it contains only `flux.meta`. Separate code
generation adds exactly one `flux.o`, holding Keel-produced native code for
the crate's non-generic definitions and any instances needed by those definitions.
It is one object, or, for a library compiled as backend units, a nested `ar`
archive of `unit.o` members, one per unit. The loader extracts object bytes
explicitly; the archive needs no native symbol index. Reject duplicate members and unsupported member kinds.

`flux.meta` begins with eight magic bytes `FLUXMETA`, a little-endian `u32`
format version, and a length-prefixed compiler build identity. A section directory
follows, with numeric section tags and checked `u64` offsets and lengths relative
to the metadata member. A trailing SHA-256 checksum covers the header, directory
and section bytes; framing readers detect damaged payloads before freshness or
semantic decoding. Version 1 requires every defined section; empty sections
have zero records. Reject unknown versions, unknown section tags, duplicates,
overlapping ranges and trailing payload bytes. Container changes increment the
format version; link-record changes increment the linkage ABI. Compiler identity
rejects metadata from other IR builds. There is no migration or best-effort decode.

Use explicit numeric variant tags, little-endian fixed-width integers, `u32`
record counts and byte lengths, UTF-8 strings, and canonical record ordering.
Never serialize Rust enum discriminants, memory layouts, pointers, `usize`,
interner handles or hash-map iteration order. Structural type records may refer
to an artifact-local type table to share repeated subtrees. The decoder checks
bounds, tags, UTF-8, arithmetic overflow, nesting depth and allocation budgets
before allocating or indexing. Malformed input returns an error, never a panic.
Each string/vector/table record is limited to 1,000,000 bytes or elements;
metadata is limited to 512 MiB. Encoding and decoding enforce the same record
limit. Packed references allow at most 256 crate slots, including the crate itself.
Compression, lazy decoding and mmap are deferred.

## Metadata sections

| Section | Required information |
| --- | --- |
| Identity | Crate name and package/source identity, edition, compilation configuration, crate hash, dependency hashes and aliases, compiler identity, target and artifact capability flags |
| Strings and sources | Symbol spellings; diagnostic file paths, source text and byte ranges; expansion origins and file relationships |
| Items and resolution | Crate-local modules, all item kinds and owners, fields and variants, visibility, generics, paths, attributes that affect semantics, resolved namespaces and re-exports |
| Macros | Exported declarative token trees, token spacing, spans, definition edition, defining crate and hygiene context graph; proc-macro export descriptors |
| Signatures | Function and field types, trait definitions and defaults, impl headers, predicates, projections and associated types, constant types, opaque bounds and hidden types |
| Regions | `RegionSigs`, binders, outlives requirements, region rows and their ordering, parameter variances and closure requirements |
| Items by name | For a library without object code: a hash of each item's path and of what compiled code reads of it, whether dependents can reach it, and the crates it was built with, for executables that compare two builds of the library |
| Bodies | Checked, generic MIR templates, inline and const function MIR, constant initializers and values, closure bodies, promotions and source maps |
| Link requirements | Defined and imported stable symbols, native libraries, object target and ABI settings |

Encode the whole crate's semantic item slice initially, including private items.
Public signatures, hidden types, macros and MIR can reference private definitions.
Include all impl headers, not only impls reached by a particular consumer, so
coherence and selection have the same inputs as whole-graph compilation.
Rebuild derived indexes such as impl lookup and associated-item lookup from the
loaded records. Do not persist solver caches, inference state, locks or arenas.
`TyKind::Infer`, error types and bodies containing compiler bugs cannot be written
as successful artifacts. Hidden opaque types remain inaccessible to ordinary
name lookup but available for auto-trait queries and code generation.

MIR templates precede instance substitution (`flux_mir::mono::subst_body`).
Store all body-local IDs and the supporting closure/callable recipes, region data,
constant allocations and source mappings they reference. Preserve the phase at
which drops and intrinsics are expanded. A generic or const body must never
require dependency HIR inference as a fallback. Include the transitive body
requirements of serialized templates, including private const helpers.

The metadata-only checking milestone can omit non-generic runtime MIR. It must
reject executable builds that need absent code. An intermediate executable
comparison can retain all MIR until the object milestone supplies that code.
An inline body does not permit dropping its out-of-line definition when an
address or a call still requires it.

Store proc-macro names, kinds and host artifact identities, not loaded process
handles or executable bytes masquerading as target code. Descriptors identify
canonical host executable/dylib paths, their SHA-256 contents, platform,
protocol and export selector. Loading checks the actual host export catalog;
expansion rechecks its files. Each compilation graph pools restored host state,
while invocation crates and independent graphs remain isolated. Attribute,
derive and function exports keep their kind and helper declarations. The host
implementation source is never read while restoring a descriptor.

Host macros can observe undeclared state, so packages containing them decline
freshness reuse. Crate identity includes their actual output tokens and hygiene,
including body-position outputs, so a changed expansion invalidates downstream
artifacts even when source and host executable contents stay the same.

## Identity and freshness

Use a specified deterministic digest (SHA-256) over canonical bytes, rather than
Rust's process or implementation-dependent hashers. The crate hash covers the
package/source identity, target kind, edition, cfg/features, semantic and codegen
options, the compilation directory, source contents and paths, compiler identity and exact dependency
hashes. Include macro-host inputs and other tracked environment/generated inputs
when supported. HIR records the actual paths and SHA-256 contents read by
`include!`, `include_str!` and `include_bytes!`, and the observed values or absence
of variables read by `env!` and `option_env!`. These observations enter crate
identity. Freshness also checks symlink targets and absent module alternatives;
modification times alone never establish freshness. Dependency aliases belong to the consuming crate's input.
Package compilation records the canonical manifest path, package name and
declared version. Distinct package versions or source identities remain distinct
even when their crate names and physical source files match. Do not include output paths or archive timestamps.

The compiler identity must cover compiler sources, embedded library contents,
the pinned Keel revision and build configuration that changes compilation.
The implementation hashes the running compiler executable with SHA-256. This
covers linked compiler/backend code and embedded libraries, including dirty
builds; the executable's installation path is not hashed. If the executable
cannot be read, artifact creation/loading fails rather than guessing identity.
Staged-suite lookup will record device, inode, size, modification and change
times (including nanoseconds) beside the hash. A complete stat match reuses the
recorded identity; every mismatch takes the full content-hash path. A copied
executable can therefore accept the same suite, while a dirty rebuild rejects it.
A release string or Git HEAD alone is insufficient. The object capability also checks target triple,
ABI/layout revision, panic strategy and codegen settings.

The loader validates the header, expected crate identity and dependency hashes
before committing records. A check-only artifact is never accepted as linkable. Link requirements record
an object checksum alongside the target and ABI revision; loading rejects a
damaged or substituted object.
A mismatched version, build, target or dependency yields a short error naming the
artifact and requiring a rebuild. Explicit artifact loading does not silently
fall back to dependency source. Package freshness separately compares recorded
inputs with current files; an internally valid artifact can still be stale.
Hashes detect mismatches, not authenticity.

### Interface hashes

A package library built without optimization publishes an interface hash
where dependents would see its crate hash. The identity section keeps both: the
published hash, which dependents record, check and fold into their own hashes,
and the crate hash, which decides whether the library itself can be reused.
The interface hash covers what such a dependent reads: the item and signature
sections with source positions left out, the function summary, the MIR of
generic, `#[inline]` and `const` functions and of every closure and constant,
and the dependencies' published hashes. A built program compiles its
dependencies' outstanding generic instances, closure bodies included, so every
closure counts. The dependents of a checked library (`flux check`), and of one
that a debug build compiles with the whole program, generate no code. The hash
of such a library covers only the closures they can name: those of the
functions above and of functions that return `impl Trait` or are `async`. Those
bodies record each position as a file, line and column, which is what a panic
location shows. A `#[track_caller]`
function's definition is recorded the same way, since a call through a pointer
reports it. An edit to any other function's body keeps the interface hash, so
dependent libraries stay fresh. The library also names its symbols with its
published hash, so a dependent's object still links.

That narrower hash also covers only the items that such dependents can reach.
They reach what public modules export, all macros, and then everything that the
rows of a reached item refer to. This includes the private types of fields, the
hidden types of `impl Trait`, and the functions that constants call. They also
reach the public items in the inherent `impl` blocks of a reached type, and
every `impl` of a reached trait, unless it is for an unreached type of the same
crate. The other items are hidden: a library can add, change or remove a
private function, method or type, and its dependents stay fresh. Every package
library with an interface hash of its own records which rows are hidden. A dependent
that writes a reference to a hidden row of a library with the narrower hash
fails to encode.

An executable links its dependencies' code, so its own hash and freshness use
their crate hashes. The object of an optimized library copies small bodies of any
function and inspects others, so a library with one publishes its crate hash.
Optimized programs compile their libraries' code themselves, and their
libraries publish the narrower hash.

The source hash and the interface hash each bind a local SHA-256
digest to the length-prefixed request configuration and the dependency identities
in slot order. Package source aliases and macro origins use archive
order. Standalone source hashes sort resolved dependencies by hash so
that the order of extern arguments does not matter. An incremental
build can recompute both identities after proving that a dependency
edit leaves the local records unchanged. The local interface digest covers
two others, of the declarations and of the code, which are computed side by
side. The archive format still stores only the final hashes. The compiler identity invalidates archives from
earlier compilers.

## Remapping and loading

Artifact item references are `(crate slot, item kind, local index)`. Slot zero
means this crate; other slots name exact dependency hashes. Assign local indices
in deterministic arena order. The item section lists the positions of the hidden
rows of each table (see [Interface hashes](#interface-hashes)). Dependents
number the other rows first and the hidden ones after them, so a new private
item moves nothing a dependent refers to. Use
explicit ownership maps rather than assuming that every crate occupies a
contiguous range in every process table. Dependencies are loaded first and
deduplicated by identity and hash; aliases do not duplicate them.

Loading has two passes. First validate into temporary wire records and reserve
all destination IDs for modules, functions, structs, traits, impls, constants,
aliases, macros and files. Then fill records through per-kind remapping tables.
A contiguous append can implement a mapping as an offset, but references to
other crates always go through their maps. Check kind and index on every edge.
Reserve all IDs before filling to handle mutually referring items.

Re-intern strings by spelling and types by their structural `TyKind`, rewriting
all embedded item references first. Preserve parameter and binder indices as
local indices, not arena offsets. Rewrite `CrateId`, `FileId`, restricted
visibility modules, closure owners, macro definition crates (`$crate`), hygiene
contexts, constant relocations and MIR item references too. Source/node keys
need explicit artifact-local maps; raw `NodeId` values cannot identify unrelated
syntax trees. Included-source coordinates are encoded as file identities plus
relative byte offsets and receive fresh coordinate intervals on load. Call-site
positions use the same mapping. Embedded source is for diagnostics, never a
source re-check path.

Append the remapped crate to `ItemTree` and its entries to `Signatures`; install
its def-map scopes and merge derived trait/impl indexes. Downstream declarations
still undergo coherence, privacy and well-formedness checks against the loaded
interfaces. Mark loaded bodies as checked and route mono/const queries directly
to decoded MIR. Build temporary state before publishing so a failed load cannot
leave a partial crate visible. Keep privileged embedded-library identity under
compiler control; an input artifact cannot grant itself `is_core` privileges.

## Symbols and linkage

A package library may record an edit-stable native namespace after the
structural instance requirements in its linkage section. Readers use the
published interface hash as the native namespace when the record is absent.
The interface hash still identifies the semantic dependency in either case.

The existing legacy-style mangler is a starting spelling only. Its instance
hash currently includes arena indices for some types. Replace those inputs with
stable crate identity, item kind/local identity and structural generic arguments.
Every non-generic definition has one owning object and one strong definition.
All cross-object call conventions must be fixed independently of whole-program
address-taken analysis; exported functions need a consistent reified convention
or explicit shims recorded in metadata.

Use content hashes for immutable data and vtables. Hash target/layout, alignment,
bytes and relocations expressed as stable symbols plus addends. Vtable keys
include the structural object/concrete types and ordered method/supertrait
entries. Use distinct symbol domains for strings, promotions and vtables.
Mutable statics and identity-sensitive allocations use their owning crate/item
identity; equal initial bytes must not merge their addresses. Recursive allocation
graphs need canonical allocation identities rather than recursive byte hashing.

Use hidden `weak_odr` definitions for duplicate generic instances and their
shims, with identical stable symbols, ABI and bodies in every object. Keel
recognizes weak ODR symbols when selecting AArch64 address relocations and
resolves each weak copy's unwind records to that object's body.

Hidden definitions are private externs that resolve and coalesce across objects
within one executable. Fluxlib has no dynamic-export or interposition contract;
source visibility does not imply a dynamic symbol export. Imported C declarations
keep their external linkage. Hidden visibility is an image-local linkage policy,
not a workaround for the older Keel address-relocation bug.

Hidden strong definitions set `noninterposable`, so Keel's Full tier can inline
direct calls within their owning object while retaining the exported definition.
Hidden `weak_odr` instances set `no_semantic_interposition` instead. The linker
may keep another object's copy, so they promise an equivalent body, not an exact
binding. Keel inlines direct calls to them from `dcd44219` on. The definition
keeps its linkage, so the instance keeps one shared address. Separate objects
still prevent inlining non-generic functions across crates, and use the fixed
reified calling convention rather than the whole-program fast convention. The
tree pipeline fixture currently runs slower through separate objects.
Cross-crate inlining and fixed calling conventions remain follow-up work.
The [cross-crate inlining proposal](FLIB_INLINING.md) describes local direct-call
copies with canonical function addresses and deterministic eligibility.

Native regressions verify one shared generic definition and equal function
addresses, data relocations, vtable calls and optimized/unoptimized output on
arm64 macOS. Immutable local data can use object-local copies; exported shared
data needs the tested coalescing rule.
The executable alone owns the C `main` wrapper and embedded runtime definitions.
Link each dependency object once, in addition to downstream monomorphizations.

## Staged built-in suite

`fluxc build-builtins` eagerly checks every built-in function and constant, then
writes one trusted `flux-builtins.flib` beside the executable under `target/` or
`out/`. It contains the interleaved `core`, `alloc` and `std` prefix, complete
source records, signatures and checked MIR. Ordinary user artifacts cannot load
compiler-owned roles. There is no build script or first-run cache creation.
The MIR has a second table, for code generation without optimization. It holds
the functions that change when the small ones are inlined into each other
([ARCHITECTURE.md](ARCHITECTURE.md#inlining-in-the-built-in-libraries)).

The default suite holds metadata. Each program emits the built-in functions it
reaches at its requested optimization tier. `build-builtins-object`
also stores one object containing all non-generic definitions; `-O` selects its
Full tier. A consumer uses that object only at the same tier, otherwise it uses
the MIR. `FLUX_BUILTINS_MIR_ONLY=1` disables native suite objects for comparison.
Keel currently strips whole input sections, so it cannot remove an unused
function that shares a live object's text section. This makes an eager native
suite object a binary-size tradeoff, rather than the default.

The header records the executable's SHA-256 and its device, inode, size, and
nanosecond modification and change times. Matching stat fields avoid hashing
the executable again. Any mismatch requires the full content hash; copying the
compiler can still accept the suite, while a dirty rebuild rejects it. Missing
or stale suites select source mode for the process; when stderr is a terminal,
a stale suite also prints a note asking for `fluxc build-builtins`. Corrupt
matching suites name the artifact and instruct the user to run
`fluxc build-builtins` again.
Staging validates an existing matching suite without rebuilding it. New contents
are written to a temporary file in the same directory and renamed into place.
Before writing, staging decodes the new payload with every check, including
MIR type checking. A suite loads only for the compiler binary that staged it,
with a matching checksum, so the loader skips the MIR type checks.

Each function body has its own record, which the loader decodes when a
compilation first reads that body. Beside the records, the suite stores what a
compilation needs to know about every function: the functions it names, whether
it constructs a coroutine, and which type parameters it can drop. A compilation
finds what it reaches from those rows and borrows the suite's bodies. Closures,
constants, values, signatures and the item tree are decoded when the suite loads.
The item tree and the signatures are split into parts of at most 1,024 and
2,048 rows. Each part is a record of its own, and the item parts share one name
table that comes before them. The suite also stores the number of rows of every
table, so a compilation can decode the rows of its dependencies, which refer to
positions after the suite's, while the suite itself decodes. The loader decodes
the parts on as many threads as the compilation may use, then joins them in
order and builds the signature indexes. For a suite without a native object, a
process other than the daemon keeps the archive buffer as the storage of the
bodies it has not decoded yet.

An atomically written `flux-builtins.flib.stamp` caches the suite file's own stat
fields after staging, and the stat fields and hash of the executable that last
loaded the suite. The loader compares the suite fields with its opened file and
skips the payload checksum only on a match. A missing/stale sidecar uses the
checksum. The executable fields let a copied or relinked compiler, whose stat
fields no longer match the header, skip the executable hash after its first
load. A load that had to hash either file rewrites the stamp (ignoring write
errors); it never rewrites the suite. A stale suite records the new
executable's hash as well, so later processes select source mode without
hashing.
Explicit staging repairs a missing/stale stamp without rebuilding or rewriting
a matching suite. The captured file hash must match the bytes staging verified.

`FLUX_BUILTINS_SOURCE=1` forces source mode. `FLUX_BUILTINS_TRACE=1` reports the
selected mode, identity check and suite load time. The CLI selects its mode once;
suite mode forbids later access to source `Core`, including its process cache.
In-process library consumers keep using their existing caches unless they
explicitly request suite providers.

`just build` stages after building. The test runner stages the compiler emitted
by Cargo before launching tests, including filtered and changed-target plans.
Plain `cargo build` and `cargo test` do not require a staged suite. The source
native target forces source mode, and the suite target stages its own scratch
compiler to compare both modes. Neither the runner nor compilation assumes that
an existing suite remains fresh after another compiler build.

### Initial suite measurements

On arm64 macOS, the same 34,147,768-byte test-profile compiler built hello in
three fresh processes per mode. The following are medians at None; every native
output matched. The optional object was compiled at None as well.

| Mode | Build wall time | Peak compiler RSS | Executable bytes | Link time |
| --- | ---: | ---: | ---: | ---: |
| Source | 0.688 s | 171 MB | 83,840 | — |
| MIR suite, default | 0.241 s | 222 MB | 83,840 | 6.49 ms |
| Native suite, optional | 0.273 s | 241 MB | 2,333,312 | 18.50 ms |

At Full, source/MIR/native build medians were 0.692/0.249/0.270 seconds.
The Full native-suite executable was 2,366,336 bytes. The MIR suite loaded in
about 197 ms and occupied 12.92 MB on disk. Cold MIR staging took 2.122 seconds;
its matching no-op took 41.5 ms and left the file unchanged. Native staging took
2.418–2.736 seconds and its no-op about 50 ms. These are local measurements, not
a statistical performance guarantee.

Before suite stat caching, a separate three-process trace measured 194.8 ms of loading: 1.7 ms for file
reading/archive framing, 0.010 ms for executable identity, 36.0 ms for checksum,
19.8 ms for HIR/source records, 10.4 ms for types/signatures, and 128.1 ms for
MIR/values. The phase medians need not sum exactly to the median total. These
figures predate decoding function bodies on first use.

With the suite stat cache, three fresh None builds measured 0.202 seconds and
220 MB peak RSS, against a 0.681-second/169 MB source control. Loading took
160.9 ms, including a 0.035 ms checksum-cache check. Cold staging took 2.223
seconds; its matching no-op took 42.8 ms. This follow-up used the same setup but
a compiler with the stat-cache change, so it is a separate measurement group.

## Delivery and acceptance

1. Commit this design and link it from the Cargo integration later gates.
2. Add the archive and handwritten binary codec, then structural types,
   predicates, paths and signatures. Test round trips, invalid tags, truncation,
   version/build mismatches and decoding after unrelated interner allocations.
3. Load one user crate into a differently populated graph. Compare downstream
   diagnostics with whole-graph checking, including aliases, re-exports, private
   fields, macros, constants, generics, regions and opaque auto-trait behavior.
   Run with dependency source unavailable and prove its check path is not called.
4. Add stable symbols, one object per crate and linking. Compare output and exit
   status with whole-graph Flux and rustc, optimized and unoptimized. Exercise
   repeated generic instantiation, statics, vtables and same-named crates.
5. Make `flux package build` write and reuse one `.flib` per library. Write
   atomically and test invalidation through transitive edits and configuration.
6. Persist embedded libraries only after `perf/library-cache` lands on `main`.

Keep codec primitives small and compatible with Flux's own libraries. Place
semantic codecs beside the IR they encode, with archive/driver assembly above
those crates; add no serde dependency or dependency from type IR to MIR/codegen.
If a shared codec crate becomes necessary, update the frozen compiler graph and
HIR/type/MIR self-host harness graphs together. Run the HIR and type self-host
targets when changing that dependency graph.

Each milestone gets its own local Conventional Commit and scoped validation.
No Cargo compiler adapter, general resolver expansion, cross-version artifact
compatibility, arbitrary proc-macro loading, cross-target linking or built-in
library persistence is established by the first milestones.

## Loaded-state integration

`flux_hir::lower_source_on` appends and lowers only the source crate above an
already loaded item tree. `flux_ty::flib::LoadedTypes` captures the checked
signature tables and source arena boundary; `signatures_from` resolves only
new declarations. `flux_mir::imported::ImportedMir` supplies checked MIR without
requiring imported HIR or inference records.

`ImportedMir::required_functions` produces one root bundle from imported calls,
vtables, promotions, constant allocations and the concrete instances required by
dependency objects. Function roots feed type checking and MIR construction;
concrete instance roots retain generic arguments for codegen. This matters even for an unused emitted library function: its object
may still contain references to embedded runtime functions. Lookup through the
provider decides whether a visited body is already checked.

For indexed MIR, the writer groups closure records in batches of 128 once
there is a full batch. Smaller tables use the serial encoding. Managed checks
and debug builds with deferred native closures read the index, recorded
callees, promoted vtables and coroutine owners. They decode and validate a
group when a consumer requests one of its bodies. The summary of a large
function table records the same facts, so finding the runtime roots reads no
function body either. Standalone imports and ordinary native builds validate
closure bodies when they load the archive.

The in-memory function table holds a shared pointer for each present body.
Deferred functions leave empty pointer slots. Forking an import graph shares
eager bodies until a consumer mutates one. The archive still stores bodies
by value.

Linkage ABI 2 records concrete instance requirements from the producing object's
actual monomorphization traversal, before imported definitions are excluded from
emission. Retained but unused generic MIR is not another source of object roots.
A function ID alone cannot describe a generic built-in call required only by an
upstream object. ABI 1 is rejected before reading the instance stream, with a
request to rebuild the artifact.

Symbolic exported templates use structural substitution and conservative local
implementation reachability. Concrete monomorphization still normalizes types
and resolves trait instances. Private helpers reached through fixed associated
type projections and opaque iterator returns have native boundary regressions.

Runtime `TypeId` uses 128 bits of a structural SHA-256 fingerprint after the
solver's existing normalization and binder canonicalization. Definition keys
contain crate identity, definition paths and disambiguators, with included
spans converted to file-relative positions. A collision between different
canonical keys is an internal error. Independent signature forks have separate
identity caches; clones inside one compilation share the cache.

## Built-in suite plan

After the user/provider/package gates pass, an explicit `fluxc build-builtins`
staging command will write `flux-builtins.flib` beside the built compiler under
`target/<profile>`. There is no `build.rs` and no first-run creation. The staged
suite will contain the compiler-owned `core`, `alloc` and `std` prefix in its
original item/file order, including diagnostic paths, include coordinate ranges,
roles and privileged lookup tables. User artifacts cannot enable this trusted
loader. The source path and suite path use the same suite/core-role identity.

CLI startup will select a matching suite or source mode for the whole invocation.
Missing and build-mismatched suites use source mode; a corrupt matching suite
will report its path and request `fluxc build-builtins` again. Staging uses an
atomic replacement in the same directory. A source override keeps native source
coverage in the runner. In-process tests retain the per-process library cache.

Measure native object size, link time and the run corpus with a complete suite
object versus reached-function emission from suite MIR. Record the object
optimization tier explicitly, and do not change debug/release library semantics
by accident. Preserve shared generic definitions and their image-local visibility when
comparing these strategies.
