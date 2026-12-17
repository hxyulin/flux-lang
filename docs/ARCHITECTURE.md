# Architecture

flux is a Cargo workspace:

| Crate | Role |
| --- | --- |
| [`flux-cli`](../crates/flux-cli/src/lib.rs) | `fluxc` and `flux` commands, package planning and daemon transport |
| [`flux-driver`](../crates/flux-driver/src/lib.rs) | Compilation sessions, dependency loading, semantic archives and native build orchestration |
| [`flux-metadata`](../crates/flux-metadata/src/lib.rs) | Fluxlib format, freshness checks, target configuration, diagnostics and built-in libraries |
| [`flux-proc-macro-host`](../crates/flux-proc-macro-host/src/lib.rs) | Loads and runs procedural macros and resolves their archived exports |
| [`flux-proc-macro`](../crates/flux-proc-macro/src/lib.rs) | Token trees and the runtime used by procedural macro crates |
| [`flux-syntax`](../crates/flux-syntax/src/lib.rs) | Source text to lossless syntax trees, and the typed AST over them |
| [`flux-sourcegen`](../crates/flux-sourcegen/src/lib.rs) | Generates the typed AST from [`flux.ungram`](../crates/flux-syntax/flux.ungram) |
| [`flux-hir`](../crates/flux-hir/src/lib.rs) | Item tree and HIR: function bodies with names resolved |
| [`flux-ty-ir`](../crates/flux-ty-ir/src/lib.rs) | Types, predicates and signatures, shared by the solver and the type checker |
| [`flux-solve`](../crates/flux-solve/src/lib.rs) | Trait solving outside bodies, and queries over signatures |
| [`flux-ty`](../crates/flux-ty/src/lib.rs) | Type inference and checking |
| [`flux-mir`](../crates/flux-mir/src/lib.rs) | MIR: control-flow graphs built from typed HIR |
| [`flux-codegen`](../crates/flux-codegen/src/lib.rs) | MIR to keel IR, objects and executables |
| [`flux-intern`](../crates/flux-intern/src/lib.rs) | Global, thread-safe string interning (`Symbol`) |
| [`flux-arena`](../crates/flux-arena/src/lib.rs) | Bump allocation and typed index arenas |

Each semantic stage consumes the preceding stage's data. Source loading goes
through `SourceDb`; backend object emission and executable linking are exposed by
`flux-codegen`. The CLI parses arguments, plans package jobs and runs programs.
[`Session`](../crates/flux-driver/src/session.rs) coordinates the process-wide
compiler caches and daemon hooks. A daemon request installs its environment
for all workers until the request finishes. The CLI calls
`Session::clear_caches` on shutdown. The built-in libraries stay available
for the lifetime of the compiler process.

`flux-metadata` validates the archive format and tracks input freshness.
`flux-driver` maps the validated sections into HIR, types and MIR. Its
[dependency loader](../crates/flux-driver/src/flib_build/dependencies.rs)
selects the import mode and checks whether a saved graph matches the
current request. A native build can reuse checked imports after it validates
their correspondence with the linked libraries and attaches current objects.

Within HIR, `item_tree` owns the data model. Its `collect`, `attributes` and
`generics` modules handle collection policy, attribute admission and generic
syntax separately. Type checking separates written-type resolution (`resolve`)
from signature construction (`signature`) and per-body inference.

The type representation (`Ty`, predicates, `Signatures` and their region
tables) is `flux-ty-ir`'s. Trait solving is `flux-solve`'s: it depends on
`flux-ty-ir` and not on `flux-ty`, so it cannot reach into inference.
`flux-ty` re-exports the representation at its own paths, but not the
solver: every crate calls the solver through `flux_solve::`.

`traits::RigidSolver` shares caller memberships, associated equalities and
implicit `Sized` facts across signatures, rigid inference queries and MIR.
It borrows the caller evidence and keeps original memberships separate from
normalized keys. Candidate discovery does not prove an impl's conditions;
MIR must still prove the lifetime relationships using occurrence tables.
Body inference keeps ownership of unification variables and delayed obligations.
Context-dependent header matches stay outside the structural header cache.

`Ty::children` and `Ty::map_children` define structural traversal, including
callable recipe captures. Inference resolution and substitution share those
mechanics. Stored fields, drop requirements and variance still use specialized
walks: a type argument is not necessarily stored data.

MIR relates normalized types through checked region rows. Row cursors preserve
root and child order instead of manually slicing erased projections. Function
pointer binder proofs live separately in `borrowck/regions/callable`.

Codegen's `lower/abi` classifies Rust fast, reified Rust and C arguments. Signatures,
caller marshalling and callee loading consume the same classification. Native C
physical layouts remain separate from Rust's scalar leaves.

Trusted embedded intrinsic declarations resolve once to `flux_hir::Intrinsic`.
Evaluation, monomorphization and codegen implement their own stages using that
identity. Backend failures expose `flux_codegen::Error::stage()` and standard
error sources while retaining existing diagnostic text.

## Build reuse

The native package driver schedules dependency-ordered crate jobs under one
worker budget. Jobs share immutable built-in items, signatures and MIR, and
the synchronized symbol and type interners. Each job owns its source and
dependency state, forks runtime type identities and creates solver caches on
its worker thread. Worker stacks reserve 8 MiB for recursive parsing and
constant evaluation.

The first executable of a build compiles the libraries. Executables that need
no other library then compile beside each other: at most one for every three
jobs, each with an equal share of them, and all borrow idle slots from one
pool. In a release build they start as soon as the libraries are built, beside
the first one. Without optimization they start when the first one is done,
because it also compiles the instances that the others link. They start only
while the library files that they read stay below 256 MiB together, because each
holds its whole program in memory. Checks run beside each other in the same way,
without that limit. A daemon handles executables in turn, since it keeps the
state of the last one.
Tests run when all executables are built, and documentation tests run last.

Freshness records reuse complete crate artifacts and executables. Release
executables, and those with native link inputs, cache checked dependency MIR,
then lower one whole-program module, which large programs compile as cached
units. Other builds keep the object of each dependency. An optimized object
holds every function its library offers, and the executable waits for all of
them, while a program uses few. A clean release build of 25 benchmark kernels
took 2.76 s from objects and 1.11 s as one program, and the kernels ran as
fast. Without optimization, objects make a build after an edit cheaper.
Native records re-resolve archives, search paths, runtime files and SDK interface
semantics, and verify the bytes actually consumed during linking.

A job in a package graph reads a dependency's items, signatures and constant
bodies when it loads the artifact, and the rest of its MIR on first use
(`flux-mir/src/flib_chunks.rs`, `flib_closures.rs`, `flib_values.rs`): function
bodies in chunks, closure bodies in groups of 128, and large plain data, which
is a constant or immutable static made of integers, booleans, floats,
references, aggregates and enum variants. Plain data names no function, vtable
or static, so finding what a program reaches never reads it. A job that links
dependency objects reads the closures while loading. A whole program emits
every static, so it reads the deferred static data on another thread while it
checks its crate and collects instances. An unoptimized whole program starts
from the dependency graph that its package library loaded in the same build,
and adds only that library. A compiler built with debug assertions reads and
verifies everything while loading, unless `FLUX_DEFER_DEPENDENCY_MIR` is set.

An unoptimized executable linked with dependency objects records its own
object files. When only dependency contents changed, with the same sources,
configuration and published dependency hashes, it links again from those files
(`Relinked`). The global symbols the dependency objects define and need must
also match, because its own objects define the generic instances its
dependencies need and import the ones they define.

An unoptimized whole program that compiles in units lowers only what an edit
reaches (`flux-codegen/src/lower/reuse.rs`, `lower/lazy.rs`, `summary.rs`).
Unit placement and unit keys read a definition's name, what it refers to, a
hash of its contents and a few flags, never its body. A build keeps these
summaries, with the definitions each instance made, in
`<executable>.lowering-summaries`. Lowering an instance reads its own MIR body,
what the rows of the crates' items cover, and which instances are reified,
because that picks a callee's calling convention. A library's artifact holds a
row for each item (`flux-driver/src/crate_rows.rs`): its path and a hash of the
declaration, signature, constant or evaluated body that compiled code reads of
it. The environment key hashes the compiler, the configuration, the names of
the crates and the reified symbols. With an equal key, the build compares the
rows of both builds. An item that only one build has does not matter to the
code that both have, unless it is an `impl` block whose header names no new or
removed type or trait. Such a block, or a row that differs, affects every
instance whose function or type arguments name an item of its crate, and if
dependents can reach it, of a crate built with that one. Those instances are
lowered again. A body that rows cover needs no identity of its own; any
other body is identified by a hash of its crate's code. An instance with the same
symbol and body identity is not lowered: its functions, and the
helpers and data they reach, enter the module as names with summaries. The
units are planned from summaries and lowered definitions alike. The
definitions that the units without a cached object hold or declare are then
lowered and compared with the hashes in their summaries; if one differs, the
build lowers every instance instead. In such a program a function keeps the
attributes of its callees as lowering wrote them, and each unit sets them from
its own definitions and declarations, which its key covers. Building `fluxc`
after an edit in `flux-cli`, 460 of 199,454 instances are lowered, then 8,382
definitions for the one unit that compiles. A thread reads and decodes the file
while the front end runs, and the build uses it only if its environment is the
same.

The same file holds the graph of the program's instances
(`flux-mir/src/mono/graph.rs`): what each one uses, in the order a scan finds
it. Scanning an instance reads what lowering it reads, except the reified set,
so the use lists of the same instances stay valid. The next build walks the
graph from the program's roots and scans only the instances that are new or
would be lowered again. The walk follows the lists in
order, so it gives the instances of a full scan in the same order. The graph
stores items by number, and the next build renumbers them by their rows if
items were added or removed. An instance known from
the graph also keeps its summaries without its symbol being made again, and
its calls through C pointers are not checked again. A later graph adds its new
instances after the old ones and is dropped once most of it is unused.
`FLUX_LOWERING_SUMMARIES=verify` also scans every instance and fails the build
if the two collections differ.

`flux daemon` (`flux-cli/src/daemon.rs`) runs builds in one long-lived process,
which receives each client's standard streams over a Unix socket. It keeps the
summaries of the last four programs in memory and writes no file for them.

Between requests the daemon polls the sources of the local packages the last
build planned (`daemon::watch_packages`, called by the planner) and, once they
settle after a change, runs that build again with its output discarded. The
next request is an ordinary build that finds fresh artifacts, so its output and
exit code never come from the background build.

Procedural macros still execute before their consumers can reuse checked code.
After HIR lowering, the canonical crate identity includes actual expansion tokens,
hygiene, includes, environment observations and exact dependencies. An unchanged
identity can reuse checked MIR/native results after current diagnostics pass.
This is crate-level reuse; per-body results are not persisted. Definition keys
include source revision identity and are not edit-stable query keys.

`flux-ty-ir::query_identity` supplies separate edit-stable paths and reverse
lookups for query references. Callers supply crate namespaces independent of
source revisions and fingerprint query inputs separately. Impl headers identify
method owners; ambiguous, generated and unsupported definitions decline reuse.
These keys do not replace artifact or runtime type identities.

The opt-in fast-build backend partitions reified Rust functions into fixed
symbol-hash buckets for functions and shared data. Private read-only data follows
its sole consuming unit through initializer references, reducing cache misses
when literal contents change. A monotone worklist propagates consumer sets through
cycles; shared, mutable and unreferenced data retain symbol-hash placement.
Units carry only needed derived declarations, and canonical symbol order keeps
cache keys independent of traversal order. Source symbol paths use query identities, with
artifact fallbacks where identity is unsupported. Imported objects retain their
existing symbol contracts. The binary borrows the graph's worker budget after
its dependencies complete. Unit persistence hashes complete IR, including unused
indirect signatures, and validates object bytes before reuse. Opaque assembly
and debug context keep one module and decline this cache. Each unit retains only
its latest cached object.

Executables of a package repeat most of what they take from libraries. Their
whole programs keep compiled units in one store per output directory
(`flux-driver/src/backend_units/store.rs`), each under its key, so a program
finds the units that another one compiled. Programs that compile at the same
time claim the units that are missing: the first one compiles a unit, and the
others compile what nobody claimed, then give their job slots to the pool while
they wait. An object ends in its own hash, which each use checks. A list per
executable names its units. The last program of a process that closes the store
removes the objects that no list names.

Release executables that compile beside each other also lower what they have in
common once (`flux-codegen/src/lower/pool.rs`). An executable that has collected
its instances claims those that name nothing of its own crate and that no other
one has claimed. It lowers its claims and the instances of its own crate,
publishes the claims, and then copies the rest from the executables that claimed
them, with the generated functions and the data that those reach. Each publishes
before it waits, so they cannot wait for each other in a circle. The instances
are freed when the last executable of the build has copied them. This needs equal
dependencies, in contents and order, and then every id outside an executable's
own crate is equal too. Lowering an instance also reads whether it and its callees
are reified, and the signature that the program declares for a C function. An
instance is not copied if it refers to a name for which these differ. A program
with copies is therefore equal to the one lowered alone.
`FLUX_SHARED_LOWERING=verify` lowers everything in each executable and stops if a
copy would differ, and `0` turns copying off.

In an optimized whole program, what names the executable's own crate has units
of its own: one for every 8 ordinary functions of the crate, and one for every
32 instances over its types, each rounded up to a power of two. An instance that
only one unit uses stays with its user there, so an edit of `main` compiles
`main`, what only it needs, and few other functions. Constants and generated
functions that only the crate's code uses belong to it too. What its code refers
to has no effect on the place of the other definitions, so executables that use
the same part of their libraries get equal units. In six test executables of
`regex-automata`, 128 units are the same and two differ.

A large whole program splits after lowering (`flux-codegen/src/partition.rs`),
and so do large library objects, the own object of an executable linked with
dependency objects, and that executable's object of dependency instances. A
library's `.flib` then carries its units' objects as a nested archive.
A crate announces its metadata to dependent libraries before it lowers its own
functions. Inference, MIR building, the body checks, lowering and the backend
borrow job slots that the crate graph leaves idle
([`workers`](../crates/flux-hir/src/workers.rs)). The first three can add a
thread whenever another crate returns a slot.
Ordinary functions group by source module, and a generic instance joins its
callers when they share a unit. In an optimized whole program those instances
can fill one unit many times over, so a unit above a limit of IR values splits
again: its functions by the module or type that holds them, each instance with
the part that uses it, and what several parts use among those parts. Each unit copies the literals, vtables and small
functions it uses; a copy of a global function is private to its unit. A whole
program gives each unit without a cached object the definitions it owns, so
the unit's worker frees them when its object is done; only the functions that
units copy stay shared until the last unit ends. The dependency MIR is freed
before those units start, unless the daemon keeps the build. Calls between units keep keel's `cc(fast)` through hidden
symbols. A private definition that other units call becomes hidden too, with a
suffix from its object's identity, since two crates may hold private copies of
one function. A unit's key covers everything it contains, so unchanged units are
found without building their modules. Symbol names and `TypeId`s come from
package identities and definition paths, which survive source edits. Two builds
of one package with the same version, root, edition and `cfg` would share those
names, so linking both is an error.

An unoptimized executable whose libraries have their own objects is compiled in
two parts. The instances whose types and functions name nothing of the
executable's crate go to an object that later builds link again
([`shared`](../crates/flux-codegen/src/lower/shared.rs) decides which). The
rest is lowered for each edit, and stops at what the libraries' objects and the
kept object define. The same rule splits the kept object itself: the instances
that name no crate of the workspace outlive the edit of a library there.
A library in the workspace defines only the instances that name its own crate.
Its roots are then the functions that its own code names and those of its trait
implementations
([`named`](../crates/flux-codegen/src/lower/reachability/named.rs)), where the
roots of other libraries also depend on what imported templates select.

Compiled Flux build scripts and macro hosts have separate whole-graph freshness
records, including generated-wrapper contents and original physical roots.
Reusing their executable does not skip build-script execution. As with Cargo,
a crate that invokes a macro is fresh until its sources, its dependencies or
the host change. Files and variables a host reads on its own are not inputs,
and inputs a rustc-built host tracks are checked.

The Cargo compatibility path (`--cargo`) prepares host tools with Cargo, then
compiles the source graph together. It does not use the native per-crate reuse
scheduler. Clean-build and edit-build measurements must identify the path.

`--fast-build` selects Keel's short optimizer pipeline. `-O` retains the full
optimizer pipeline. Every tier uses full native instruction selection. Fast mode
participates in artifact freshness and has its own native output directory.

## Parsing

Parsing has three stages. Each is a plain function from owned data to
owned data, so each can run on any thread:

```text
text ──lexer──▶ LexedStr ──Input──▶ parser ──▶ Output ──build──▶ SyntaxTree
                (all tokens)  (kinds only)     (events)    (+ tokens)
```

1. **Lexing.** [`lexer.rs`](../crates/flux-syntax/src/lexer.rs) splits text
   into tokens, trivia (whitespace and comments) included, as a struct of
   arrays: a kind and a start offset per token. It never fails: malformed
   tokens carry an error, unknown characters become `ERROR` tokens.
   Punctuation is always a single character. Whether `>>` is a shift or two
   closing angle brackets is the parser's decision, so the lexer needs no
   context. It works on bytes and decodes a `char` only for non-ASCII
   input, and skips comment and string bodies with `memchr`.
2. **Parsing.** [`parser/`](../crates/flux-syntax/src/parser/mod.rs) reads an
   `Input`: the significant token kinds, the doc comments between them, and
   flags per token. One flag says whether the next token touches it
   ("joint"); others mark names with a contextual meaning, such as `union`.
   The parser glues joint punctuation
   into composite tokens (`::`, `>>=`) where the grammar wants them. It is a
   recursive-descent parser with precedence climbing for binary operators,
   and it emits a flat list of events (`Start`, `Token`, `Finish`, `Error`)
   instead of building a tree. It never sees text and never fails. An
   event is 8 bytes (error messages are kept in a side table), since a
   file produces about two per token.
3. **Building.** [`build.rs`](../crates/flux-syntax/src/build.rs) replays the
   events against the tokens into a [`SyntaxTree`](../crates/flux-syntax/src/tree.rs),
   placing trivia. Trivia goes before the next token, except that comments
   directly above an item attach to the item, so a doc comment belongs to
   what it documents. The tree reuses the lexer's arrays, merging composite
   tokens in place.

### Why events

A node's kind is sometimes known only after its first child: `a` becomes the
left side of `a + b` once `+` is seen. With events, the parser wraps a
finished node by recording a *forward parent* (`CompletedMarker::precede`)
rather than moving anything. `CompletedMarker::extend_to` does the reverse,
so attributes parsed before an expression end up inside its node.

Events also decouple the grammar from the tree library, and make the
parser's output independent of the text, which matters for reparsing a
single item.

### Error recovery

Every rule produces its node even when parts are missing: `expect` reports
a missing token without consuming anything, and `err_recover` wraps one
unexpected token in an `ERROR` node unless it is in a recovery set (tokens
that start items, or closing delimiters that belong to an enclosing rule).
List rules always consume a token or stop, and the parser asserts if it
looks at the same position too many times, so a grammar bug fails loudly
instead of hanging.

The result is always lossless: the tree's text equals the input, byte for
byte, for any input. The tests check this for every prefix of every fixture
(a stand-in for a file being typed), and the corpus test checks it across
large codebases.

### Trees

A [`SyntaxTree`](../crates/flux-syntax/src/tree.rs) is one file in four
allocations: the text, the token kinds, the token start offsets, and the
nodes. Nodes are stored in preorder, 16 bytes each: a kind, the range of
tokens they cover, and how many descendants follow them. A subtree is a
contiguous slice of the node array, so descendants are a range, children
are found by skipping subtrees, and a node's text is a slice of the
source. The tree is `Send + Sync` and has no internal pointers.

`SyntaxNode<'t>` and `SyntaxToken<'t>` are `Copy` handles: a reference to
the tree and a 32-bit index. Parents are not stored; `parent()` walks down
from the root. Later stages should refer to syntax by `NodeId` or by path,
not hold on to handles.

flux used rust-analyzer's [rowan](https://github.com/rust-analyzer/rowan)
green trees at first. They share unchanged subtrees between versions of a
file, which suits an editor reparsing on every keystroke, but every node
and token is a separate reference-counted allocation, and building them
took two thirds of parse time. flux's incremental design does not need
the sharing: it reparses a changed file whole (milliseconds even for large
files) and reuses work *after* parsing, keyed by item. The same tree is
meant to serve a language server too, rather than a second frontend.

## The typed AST

[`ast`](../crates/flux-syntax/src/ast.rs) gives the tree Rust types: a
struct per node kind (`ast::Fn`, `ast::BinExpr`) and an enum per position
(`ast::Item`, `ast::Expr`, `ast::Pat`, `ast::Type`). Each wraps a
`SyntaxNode`, is `Copy`, and finds its children on demand: nothing is
converted or allocated. Accessors return `Option` or iterators, because a
tree with errors can lack any part.

The node structs are generated from
[`flux.ungram`](../crates/flux-syntax/flux.ungram), which states what each
node may contain. Children that share a type and differ only by position
(`BinExpr::lhs` and `rhs`, an `if`'s condition and branches) are written
by hand in [`ext.rs`](../crates/flux-syntax/src/ast/ext.rs); the
generated code checks they exist. flux-sourcegen's tests check that every
tree parsed from the fixtures and the workspace (and, with `just corpus`,
every error-free file of a corpus) matches the grammar, so the AST and
the parser cannot silently drift apart.

Macro calls get a kind per position (`MACRO_CALL` for items,
`MACRO_EXPR`, `MACRO_TYPE`, `MACRO_PAT`; see [Macros](#macros) for their
expansions) so that, for example, a `let`
statement's pattern, type and initializer stay distinguishable.

### Where type checking happens

"Typed" means the AST's nodes have Rust types, not that the program has
been type-checked. The AST mirrors the source, with every parenthesis and
spelling variant, which is right for diagnostics and tools and wrong for
analysis. Semantic analysis will follow rustc's and rust-analyzer's split:

1. **Item tree:** each file's items and signatures, with path-based IDs.
2. **HIR:** each body lowered from the AST into an arena of expressions
   and patterns with names resolved and sugar removed (`for` to `loop`
   and `match`), keeping a map back to AST nodes for diagnostics.
3. **Type inference and trait solving** on HIR bodies, one body at a time,
   given the item tree's signatures.
4. **MIR** for borrow checking and lowering to keel.

## HIR

[`flux-hir`](../crates/flux-hir/src/lib.rs) builds two things from a
program's files:

- The **item tree**: every crate's modules, and every function's,
  struct's, trait's, constant's and `impl` block's name, generic and
  lifetime parameters, bounds and signature, with types, lifetimes and traits as written
  (`TypeRef::Path(u8)`, `Pair<T>`, `T: Tr<u8>`), but no bodies.
  Everything outside a body depends only on it. A method is a function
  owned by an `impl` block or a trait whose first parameter is `self`,
  with the type `Self`, `&Self` or `&mut Self`. Each trait knows its
  `impl` blocks, and each name the traits with a function of it.
  `#[derive(Clone)]` and friends become `impl` blocks here, after the
  crate's other items as in rustc, each with a method marked as derived
  (`Function::derived`), whose body is built from the struct's fields
  rather than lowered from syntax (for an enum, a `match` on its
  variants; for `PartialOrd` and `Ord` on one, a `match` that gives
  each variant's discriminant first, which values of different
  variants compare by, as rustc's expansion reads them). Structs and enums share one arena (`Struct`, with an
  enum's `variants`), since their generics, bounds, derives and `impl`
  blocks work alike; what a constructor, struct expression or pattern
  names is a struct or one variant of an enum, by index, and
  `Struct::variant` gives either's fields the same way. A variant's
  discriminant is a value when it is written as a literal or counted
  from one; one written as another expression (`A = 1 << 2`) is an
  anonymous constant (`Const::discriminant`) of the enum's `repr` type,
  lowered in the enum's module with `Self` the enum, and the variants
  after it are its value plus how many variants later they come
  (`Discriminant::Const`).
- The **def map** ([`def_map`](../crates/flux-hir/src/def_map.rs)): what
  each module's names mean, in Rust's two namespaces (types and values),
  from its items and its `use` imports. Imports are resolved together,
  repeating until nothing changes, since one can depend on another; a
  glob brings in every name visible to the importer, below explicit
  names, and a name two globs disagree on is an error where it is used.
  A path is resolved segment by segment through modules, checking each
  item's visibility from where the path is written; a name not in a
  module's scope comes from the prelude, then from crates (`core`), then
  from the primitive types. An enum's variants are in its own scope,
  before its associated items (`E::A`), and imports and globs can bring
  them into a module's (`use E::*;`). A block with items in a body is
  an anonymous module inside the item's (`Module::block`): a name not
  in its scope is looked up in the scopes around it, `self` and
  `super` skip it, and its private items are private to the module
  around it. Lowering and type checking a body resolve the names in
  such a block in its module (`Body::block_modules`).
- A **body** per function and constant, lowered into arenas of
  expressions, patterns and bindings addressed by `Idx`. Names are resolved while lowering,
  through a stack of scopes and then the item tree, so an expression
  `x` becomes `Res::Local(binding)` or `Res::Function(id)`, and `S::new`
  the associated function `new` of the struct `S`. A path whose item
  depends on types, such as `T::f`, `<T as Tr>::f`, `Tr::f`, or `S::f`
  for an `f` that `S`'s own blocks lack, is left to type checking
  (`Res::Assoc`). Generic arguments
  written in a path are kept by what they are for: `S::<A>::f::<B>`
  has `A` for `S` and `B` for `f`. Method calls stay
  unresolved until types are known. `break` and
  `continue` record the loop they leave. Parentheses disappear, and
  `while c { body }` becomes `loop { if c { body } else { break } }`, as
  in rustc, and `for pat in head { body }` becomes `match
  IntoIterator::into_iter(head) { mut iter => loop { match
  Iterator::next(&mut iter) { None => break, Some(pat) => body } } }`
  (`Body::for_loop_match` finds its parts again); ranges are `core`'s
  range structs, `a..=b` a call of `RangeInclusive::new`. Loops may
  have labels, which `break` and `continue` resolve to their loop. A
  closure (`Expr::Closure`) is part of the body it is written in: its
  parameters and bindings are the body's, its body sees the bindings
  around it but not the loops, and `return` in it returns from it. A
  `let` in the condition of an `if` or `while`, alone or in
  a chain of `&&`, stays an expression (`Expr::Let`), as in rustc's HIR,
  whose bindings the `then` branch sees. Each alternative of an
  or-pattern binds the same bindings, by name, so a binding is one local
  however it matched. A source map gives every node's text range for
  diagnostics.

A program has three crates: flux's own `core`
([`library/core`](../library/core/src/lib.rs)) and `alloc`
([`library/alloc`](../library/alloc/src/lib.rs)), built into the
compiler and compiled with every program, and the program itself, whose
files are read as its `mod` declarations name them (`m.rs` or
`m/mod.rs`). In a build of a crate graph, readers on idle slots follow
those declarations ahead of the collector
([`read_ahead`](../crates/flux-hir/src/read_ahead.rs)). The crates' items
share one item tree, with each module knowing its crate. Only `core` and `alloc` (`CrateData::is_core`) may
write `impl` blocks for primitive types, which is how `i32::MAX` and
`x.abs()` exist. `core`'s and `alloc`'s modules see `core`'s prelude;
the program's see `alloc::prelude::rust_2024` (`DefMap::std_prelude`),
`core`'s names with `Vec`, `String`, `Box`, `ToString` and `ToOwned`,
as rustc's `std` prelude, and may name `alloc` once `extern crate
alloc;` declares it (`CrateData::externs`); `vec!`, `alloc`'s exported
macro, is in every crate's macro prelude, as `core`'s are. A crate sees
only the crates before it.

`core` cannot name the program, so its part of the front end is the
same in every compilation, and is done once per process, the first
time it is needed: [`Core`](../crates/flux-hir/src/library.rs) holds
its files, parsed in parallel, which are the first files of every
`SourceDb`; its item tree, with names resolved; its constants' values;
and its function bodies, lowered when first asked for (a program uses
few of them). A program's item tree starts as a copy of `core`'s and
adds the program's crate after it, so `core`'s items keep their ids,
and `ItemTree::core` says where they end. The copy is cheap: item
arenas are [`LayeredArena`](../crates/flux-arena/src/typed.rs)s, whose
frozen part, `core`'s items, is shared through an `Arc`, and only the
tables a program may add to (the def map, each type's associated items,
each trait's `impl` blocks) are copied. Resolving the program's names
touches only its own modules, imports and `impl` blocks.

Bodies depend only on the item tree, so they lower independently (and
in parallel, later). Syntax outside the [supported subset](LANGUAGE.md)
becomes `Expr::Missing` with a "not supported yet" error; flux never
silently ignores code, and ignores only attributes that cannot change a
program's meaning (`allow`, `inline`, `doc`, ...).

## Macros

Macro calls are expanded where HIR meets them
([`macros`](../crates/flux-hir/src/macros/mod.rs)): the item tree
expands calls in item position as it collects a module's items, in
textual order, and body lowering those in statement, expression and
pattern position; calls in type position are expanded before the types
around them are lowered (`expand_types`). Expansion works on tokens
([`tt`](../crates/flux-hir/src/macros/tt.rs)): raw tokens with where
each came from, glued into Rust's (`=>`, `::`) where matching compares
them. `macro_rules!` rules are matched as rustc's `mbe::macro_parser`
does ([`mbe`](../crates/flux-hir/src/macros/mbe.rs)): the matcher is
flattened into positions, every way of matching is followed a token at
a time, and a fragment (`$e:expr`) is read by the parser
(`parser::fragment_len`) on one `Input` of the call's tokens, so a
call's cost is linear in its tokens. Macros the compiler implements
(`assert!`, `format_args!`, `cfg!`, ...) are `core`'s
`#[rustc_builtin_macro]` declarations, expanded by
[`builtin`](../crates/flux-hir/src/macros/builtin.rs). `format_args!`
expands as rustc's lowering does (string and integer literals a plain
`{}` shows written into the pieces first, as its `inline_literals`
does, so `format!("{}", 42)` needs no formatting): `Arguments::new_v1(&[pieces], &match
(&a, &b) { args => [rt::Argument::new_display(args.0), ..] })`, each
argument evaluated once and borrowed, one `rt::Argument` per argument
and trait (a width or precision from an argument is
`Argument::from_usize`), and `new_v1_formatted` with an array of
`rt::Placeholder`s (the argument, flags and fill in rustc's bit
layout, width and precision) where a placeholder has options or the
arguments are not in order. Each constructor call is at its argument,
so an unmet bound is reported there, and errors inside the string
point into it, through escapes (`source_offsets`). `std`'s printing
macros are `macro_rules!` in `core` that call `core::io`'s `_print`;
resolution finds them by name or through `std::`, never `core::`.

An expansion's tokens are written out as text and parsed as what the
call's position wants (`parser::Fragment`: items, statements, an
expression, ...) into a tree of its own, whose ranges are not its text's
but where its tokens came from (`SyntaxTree::set_origins`): each token
has a range in the file and a *group*, the file's own tokens or one
macro definition's in that file, and a node is where its tokens are if
they are all of one group and in order, and at the call otherwise. A
call's arguments keep their ranges, a local macro's definition is
pointed into, and everything `core`'s macros make is at the call, as in
rustc's diagnostics. So the HIR made from an expansion has ranges in
the file like any other, and nothing after it knows macros exist.
Items an expansion in item position makes are in a file of their own
in the `SourceDb` (`SourceFile::expansion_of`), whose diagnostics are
reported in the call's file.

Hygiene is rustc's for `macro_rules!`: each expansion gives the tokens
its definition wrote a fresh context (a number on each token of the
tree), and locals and labels are looked up by name and context
(`lower::scopes::Ident`); a context made by a macro defined in the body
being lowered also sees the bindings in scope at the definition, as
rustc's ribs do. Items are found by name alone. A macro is in textual
scope after its definition (`MacroScope`, a persistent list with jump
pointers, so finding a name is logarithmic); functions and constants
record theirs for lowering their bodies.

## Types

[`flux-ty`](../crates/flux-ty/src/lib.rs) resolves every signature from
the item tree, then infers each body on its own against them. `core`'s
signatures are resolved once per process, from `Core`'s item tree, and
a program's are resolved after a copy of them, in the same order, so
they see the same `core` as if everything were resolved together (a
test checks this for every fixture). `core`'s `impl` blocks are checked
against their traits by its tests, not on every build.

`core`'s bodies are inferred once per process too, apart from any
program ([`LibraryTypes`](../crates/flux-ty/src/library.rs)): against
its signatures alone, in `Core::hir`, a tree of `core`'s items only.
rustc type-checks `core` before the crates that use it, so a program's
`impl` blocks cannot change what a `core` body selects, and `cfg` and
the target are the host's in every compilation. Its constants are
inferred the first time any compilation needs them, and its functions
the first time a compilation reaches them; each compilation copies the
results it reaches. `check_file` asks `LibraryTypes` for every item it
`owns`, which relies on `core`'s items being a prefix of every
program's tree, with the same ids. `check_file_all`, for `core`'s
tests, infers everything again.

A `Ty` is a 4-byte handle into one process-wide table of `TyKind`s, like
`Symbol` for names: types compare and hash as integers, and a type made
of types (`*const T`) stays `Copy`. The primitive types are interned
first, so `Ty::BOOL` and `Ty::int(IntTy::U8)` are constants. Interning
takes a lock, but reading a type's kind does not: kinds live in
write-once slots of an append-only table, as symbols' strings do.

A generic item's signature mentions its parameters (`TyKind::Param`, by
index, an `impl` block's before a function's own), and a struct type
carries its arguments (`Pair<i32>`). Each use of a generic item gets new
variables for its parameters, or the types written for them
(`id::<u8>`), and `Ty::subst` gives the use's signature. A call of an
associated function also unifies its block's type (`Pair<T>` in
`impl<T> Pair<T>`) with the type it is called on, so blocks for
different instances of a struct (`impl Pair<i32>`, `impl Pair<u8>`) may
each have a function of the same name; the one whose block may be for
the receiver's type is called, and two are E0034. Each call records the
function and generic arguments it calls. A parameter has the methods of
its bounds' traits, no operators or fields, and is `Copy` only if a
bound says so.

A trait's items are generic over its parameters with an implicit
`Self` first, so a call of a trait's method, `x.m()` or `Tr::m(x)`, is
a call of the trait's function with `Self` the receiver's type. The
call's bounds (and `Self: Tr` itself) become *obligations*, met by a
bound in scope or by the one `impl` block of the trait whose header
unifies with it, whose own bounds become obligations in turn; one with
an unknown `Self`, or more than one block that may apply, waits until
types are known, and integer variables take their default before what
is left is reported (E0277, rustc's spans). Probing for a method tries
each type the receiver dereferences to, inherent methods first, then
the traits in scope whose blocks may apply, bounds included; trying an
`impl` block unifies in a snapshot of the variables, rolled back
after.

An associated type is an alias, `<T as Tr>::Out` (`TyKind::Alias`),
*normalized* to what it is where that is known: from a bound in scope
(`T: Tr<Out = i32>`) or from the `impl` block for its types. One whose
`Self` is not yet known becomes a variable, replaced when it is; one of
a type parameter without a binding stays, a type of its own. The bounds
in scope are those written with their supertraits; an associated type's
own bounds (`type Smaller: Dimension;`) are found from its trait when a
goal, method call or normalization names it, as rustc's *item bounds*
are, since they nest without end. Operators
on types other than integers and `bool`, references to them included,
are calls of their traits' methods, found through `#[lang]` names (`a +
b` is `Add::add(a, b)`, its type `<A as Add<B>>::Output`), and so are
monomorphized like any other trait call. As rustc's
`enforce_builtin_binop_types` does, where the operands are integers
past one shared reference each, they must have the same type (except
for shifts), and the result has it, before the trait's `impl` block is
known. `<` on references, through `core`'s one `impl PartialOrd<&B>
for &A`, is selected before its right operand is checked, which must
then be a `&B` (E0308), as in rustc; `==` has two such impls, so a
mismatch there is the unmet `A: PartialEq<B>` (E0277). Comparisons of
references call the referents' method with the references as they are
(`compared_refs`). In constants and `const fn`s, a call of a trait's
method is E0658 where the `impl` block is one of `core`'s for its own
types, which rustc's `core` makes conditionally `const`, and E0015
otherwise.

A closure's type (`TyKind::Closure`) is unique to its expression and
its owner's generic arguments, followed, as rustc's are, by three
types inferred like any other: its kind (`i8`, `i16` or `i32` for
`Fn`, `FnMut` or `FnOnce`), its signature, and the tuple of what it
captures. Its signature comes from a call's `Fn`-family bounds on the
parameter it is passed to (arguments that are closures are inferred
after the others, as in rustc), which also fix its kind, or from its
annotations, body and calls. Once the body is inferred
([`closure`](../crates/flux-ty/src/infer/closure.rs)), each closure,
innermost first, has its captures found as rustc's edition-2021
analysis finds them: each use of a place outside it (a binding and
fields and dereferences into it, an index stopping at the array) is a
copy, move, borrow or assignment; moved places are captured by value
and others by reference (all by value with `move`), cut at the first
dereference by value and after the last shared one by reference, and
a place used whole and in part is captured whole. Its kind follows
from the uses, and so do the methods its calls call (`f(x)` is
`Fn::call(&f, (x,))`, `FnMut::call_mut` or `FnOnce::call_once`) and
whether the bounds it was expected to meet hold (E0525). The solver
meets `Fn`-family bounds on closures, function items and pointers
from their signatures, and normalizes `FnOnce::Output` to their
return types.

An `impl Trait` in a function's parameters is lowered, in the item
tree, to a type parameter of its own after the function's others
(`GenericParam::synthetic`, `TypeRef::ImplParam`), which generic
arguments cannot give. One in its return type is an *opaque type*
(`TyKind::Opaque`): the function, its index among the function's
(`Function::opaques`), and the function's generic parameters as its
arguments, since edition 2024 captures them all. Its bounds
(`Signatures::opaques`, with the opaque type as an extra parameter)
are all that is known of it, as a parameter's are: the solver's item
bounds (`flux_solve::traits::alias_bounds`) and normalization give its methods and
associated types. Inferring the function's own body, each of its
opaque types is a variable instead (and so is the type a call of
itself returns), whose bounds are obligations; once the body is
inferred, the variable's value is the *hidden type*
(`Signatures::hidden`). Consumers of opaque auto traits wait for called
providers to publish their hidden types. A finite dependency walk rejects
recursive hidden-type cycles. Ordinary traits still use only declared opaque
bounds; auto traits additionally inspect hidden captures and retain their
lifetime requirements. MIR building gives the body's return place the
hidden types, and monomorphization (`flux_solve::traits::instance_ty`) and the MIR
validator reveal every opaque type, so code generation sees only the
hidden ones.

A type parameter is `Sized` unless it is a trait's `Self` or bounded
`?Sized` (`GenericParam::maybe_unsized`, from the item tree): rather
than an implicit predicate per parameter, as rustc has, each item knows
which of its parameters may be unsized (`unsized_params`), and a
`Sized` goal holds of every type but slices, `str`, trait objects and
those parameters, unless a bound says so. Calls check their arguments
for the callee's sized parameters, and matching an `impl` block's
header rejects unsized arguments for its sized ones.

A trait object (`TyKind::Dynamic`, [`objects`](../crates/flux-ty/src/objects.rs))
is its trait, the trait's arguments and the values of every associated
type of the trait and its supertraits, in one order (`dyn_assoc`), so
`dyn Iterator<Item = u32>` is one type however it is written. Whether a
trait can be one (rustc's dyn compatibility, E0038) and its supertraits
are read from the item tree alone
([`flux_solve::objects`](../crates/flux-solve/src/objects.rs)), as the
types that name it are resolved. Its bounds are its trait elaborated with `Self` the object
(`flux_solve::traits::dyn_bounds`), which the solver, method probing and calls of
`Fn`-family objects find as they find an opaque type's, and its
associated types normalize to what it gives (`dyn_projections`).
`coerce` unsizes a reference or pointer to a value whose type must then
implement the trait, with its associated types, and be sized
(obligations), and upcasts one to an object whose trait has the target's
as a supertrait; casts try the same coercion. A trait object has one
region slot, its lifetime bound, covariant: as written, or rustc's
default, the reference it is behind (`'static` elsewhere); elision
counts each parameter's distinct lifetimes, as rustc does, so `&dyn
Tr` has one. Borrow checking an unsizing makes what the value holds
(its slots, and its parameters by type tests) outlive the bound, and
a mutable reborrow of a trait object may shorten it, as rustc's
unsizing coercion may.

`x?` stays an expression in HIR (`Expr::Try`), since what it does
depends on `x`'s type: `core`'s `#[lang = "Option"]` and `#[lang =
"Result"]` enums are the only types with `Try` on stable Rust that flux
has. Type checking matches rustc's `Try` and `FromResidual` bounds
with the function's return type, and for a `Result`, records the
`From::from` call that converts the error, an obligation like any
other; MIR building tests the variant and returns the rest. Outside bodies, where every type is known up to rigid parameters,
[`flux_solve::traits`](../crates/flux-solve/src/traits.rs) answers whether
a predicate holds by matching `impl` headers, which flux-ty's
[`traits`](../crates/flux-ty/src/traits.rs) uses to check supertraits,
overlapping blocks (E0119, with bounds that rule types out) and blocks'
methods against their traits (E0046, E0053, ...).

A struct's bounds are not assumed where it is named, as in rustc: each
type in a signature must meet the bounds of the structs it names, and
each associated type its trait (`<T as Tr>::Out` needs `T: Tr`), given
the item's own bounds (checked by `traits`, each unmet bound once per
item, where rustc reports it), and in a body, a type
written in an annotation or path, and the type a constructor or struct
expression builds, adds them as obligations, reported at the value
whose field's type has the bound's parameter, as rustc points. A field
may name a bound's associated type (`made: S::Out`); field types are
normalized once the struct's arguments are known.

An associated constant of a trait is generic over the trait's
parameters, `Self` first, and one of a generic `impl` block over the
block's; a path to either (`T::N`, `<S as Tr>::N`, `Self::N`) records
its generic arguments, as a call does, with `Self: Tr` or the block's
bounds as obligations.

An array's length is part of its type (`TyKind::Array(T, 3)`), so
the constant a length names (`[u8; N]`) is evaluated while types are
resolved, as rustc's queries do: type checking takes a function that
evaluates constants (`check_file_with`; [`flux_mir::check_file`](../crates/flux-mir/src/lens.rs)
gives it one that infers them, builds their MIR and runs it), resolves
signatures once with the lengths it knows (those written as literals,
or named by constants whose values are literals, need no evaluation),
evaluates the constants that were missing and resolves them again,
and infers a body again if it named one only it does. A constant whose
value needs its own length is a cycle. A length written as another
expression (`[u8; N + 1]`) is an *anonymous constant*, as in rustc:
the item tree collects one per such expression in each item and body
(`ItemTree::anon_consts`, by file and node, the file being a macro
expansion's for the items it makes; `Const::anon`), of type
`usize`, lowered and evaluated like any constant; rustc's
`min_const_generics` rules (no generic parameters, no generic `Self`)
are checked as it is collected.

The MIR lens also completes coroutine `Send` and `Sync` proofs. Type inference
records deferred goals with their original caller bounds and projection
equalities. The lens lowers the required closure templates and records their
initialized suspension storage in `Signatures::coroutine_witnesses`. Captures
exist before the first poll; an await's output does not exist at suspension.
The solver then proves each deferred goal from the checked storage and captures.
Missing witnesses leave proofs pending and prevent interface export. Imported
closure MIR reconstructs these facts without adding metadata records.

Constants in types are types too: a length or const generic argument
is a `TyKind::Value` (a value and its type), a const parameter is a
`TyKind::Param` like a type parameter (the item's `generic_consts`
says which are const, and their types), and one to infer a variable.
So an array is `TyKind::Array(T, len)` with `len` such a type, generic
arguments stay one list, and substitution, unification (`[i32; ?N]`
with `[i32; 3]`), `impl` matching (`impl<T, const N: usize> Tr for [T;
N]`) and monomorphization treat them as they treat types. A generic
argument is resolved for its parameter (`resolve_generic_arg`): a path
is a type if it names one, else a constant, and a `{ expr }` block an
anonymous constant whose type, its parameter's, is known only once
the path is resolved (`Signatures::arg_tys`), so it is evaluated in
the next round. A const parameter used as a value is MIR's
`Constant::TyConst`, which substitution makes an integer, `bool` or
`char`.

Where the type an expression must have is known before it is inferred
(a `let` with a type, an argument, a field, a return value), it is
noted, and a call or struct expression unifies its result with it first,
as rustc does: `let x: u8 = id(1i32)` is a mismatch at `1i32`. The
expectation flows into the parts that are themselves coercion sites, as
in rustc: a tuple's elements, an array's, the operand of `&`, an `if`'s
or `match`'s branches and a `loop`'s `break` values, each coerced to its
part of the type wanted, which the tuple, branch or loop then has (so
`[(1, &a)]` with `&a` unsized is an array of tuples of slices, built as
one). Branches without a type wanted meet at rustc's least upper bound:
each is coerced to the type of those before, or those before to its.

Inference is unification over type variables, structural for types that
contain types:

- An unsuffixed integer literal gets an *integer variable*, which only
  unifies with integer types and defaults to `i32`. As in rustc, a
  literal directly under `as` takes the cast's type, so `300 as u8` is an
  out-of-range literal.
- `!` coerces to any type rather than unifying with it, so
  `if c { 1 } else { return }` is an integer. A variable that only `!`
  flows into falls back to `!` in every edition, as of Rust 1.100.
- Checks that need final types run after inference: literal ranges
  (rustc's deny-by-default `overflowing_literals`), the operand types of
  operators, casts, and unary `-` on unsigned types.

A method call `x.m()` looks through what `x` dereferences to for the
type with a method `m`, and records how the receiver is passed:
dereferenced so many times, then borrowed for `&self` and `&mut self` or
passed by value. A field access and an index dereference the same way.
Each step of this *autoderef* (`deref_step`) goes through a reference or,
for a type that may implement `core::ops::Deref` (`#[lang = "deref"]`),
to its `Target`, as rustc's does; the overloaded steps are recorded by
their index among the expression's dereferences
(`InferenceResult::overloaded_derefs`, `OverloadedDeref`), as `Deref`
calls until the place turns out to be used mutably (assigned, borrowed
`&mut`, the receiver of a `&mut self` method), when they become
`DerefMut` ones where the type has it, as rustc's
`convert_place_derefs_to_mutable` does; `*w` is one step. Where a `&mut
T` is used as a reference (an argument, or a `let` with a type), it is
reborrowed rather than moved, and may become a `&T`, as in rustc; a
block ending with one is reborrowed at its tail. A reference to
something that dereferences to the type expected (`&&T`, `&mut &T`,
`&Wrapper<T>`) is dereferenced until it is the reference expected, then
reborrowed (`&**r`): rustc's deref coercion, whose overloaded steps are
`coercion_derefs`.

A pattern is checked against the type of the value it matches. One that
is not a binding, a wildcard or a reference pattern sees through the
references of that type first, and its bindings then bind by reference
(rustc's default binding modes, recorded per binding and per pattern
for MIR). After inference, a body without errors gets the checks rustc
makes on patterns ([`pats`](../crates/flux-ty/src/pats.rs)): the
usefulness algorithm of Maranget's "Warnings for pattern matching", as
rustc implements it, finds whether a `match` is exhaustive and a `let`
or parameter pattern irrefutable. Patterns are constructors applied to
fields (variants, `true` and `false`, one for a struct, tuple or
reference, and ranges for integers, split at the bounds the patterns
of a column use, with an infinity past `isize` and `usize`'s ends), and
what is not covered is reported as witnesses printed as rustc prints
them. A pattern that names a constant (`N`, `0..i32::MAX`) is an
expression, typed like one; it matches the constant's value, which
type checking does not know. So the checks of a body with one wait:
`flux_mir`'s `build_file` evaluates the constants its patterns name,
from their MIR, then runs them (`check_deferred_patterns`), and does
not borrow-check the bodies they fail in, as rustc does not.

Types have no lifetimes: bodies are inferred as if every reference had
the same one, as rustc's type checking erases them, and a `Ty` stays a
handle that compares by identity. What the borrow checker needs of
lifetimes is kept beside signatures ([`regions`](../crates/flux-ty/src/regions.rs)):
for each type in a function's, struct's, `impl` block's or constant's
signature, the lifetime of each of its *region slots*, in a fixed
order (a reference's own, then its pointee's; a struct's lifetime
arguments, then its type arguments'; a closure's captures'; a generic
parameter has none, an instance gets its argument's at its place).
`slot_parts` in [`flux-ty-ir`](../crates/flux-ty-ir/src/regions.rs)
defines the order. A signature's lifetimes are its
parameters (its owner's, then its own, then one per lifetime elided
in a function's inputs or an `impl` block's header), `'static` or, in
bodies, ones to infer. Resolving them applies rustc's elision rules
and reports its errors (E0106, E0261, E0107, ...); then each struct's
parameters get their variances, and what its fields imply its
parameters outlive (`&'a T` that `T: 'a`, rustc's inferred outlives
requirements), and each function what its bounds and parameter types
say its lifetimes outlive. A function's and an `impl` block's bounds
record the slots of the types they are on and of what they say
associated types are (`I: Iterator<Item = &'a T>`), in the order of
`fn_predicates` and `fn_projections`. A trait's `impl` block is chosen
by types alone, as in rustc; what its header says of lifetimes
(`impl<'a> PartialEq for Token<'a>`, `impl Tr for &'static S`) is the
borrow checker's to enforce, below.

It also makes the checks rustc makes before borrow checking: calling an
`unsafe` function or dereferencing a raw pointer needs an `unsafe` block,
a constant or `const fn` may call only `const fn`s, a field, method or
type must be visible where it is used, and assigning a local needs `mut`,
except for the first assignment of a `let x;` binding. Telling a first assignment from a second (and use
before initialization) needs control flow, so that check moves to MIR.

## MIR

[`flux-mir`](../crates/flux-mir/src/lib.rs) turns each type-checked body
into a control-flow graph: basic blocks of assignments to locals, each
ending in a terminator (`goto`, `switchInt`, a call, an assertion,
`return`). `_0` holds the return value and `_1..=n` the parameters, and
every intermediate value gets a temporary. This is where Rust's runtime
semantics become explicit, so code generation never sees expressions:

- `+`, `-`, `*` and unary `-` wrap, as rustc does without overflow
  checks, and shift amounts are masked to the left operand's width.
- `/` and `%` are preceded by assertions that the divisor is not zero
  and, for signed types, that the operation is not `MIN / -1`. rustc
  checks these even in release builds; a failed assertion panics.
- `a[i]` copies `i` into a temporary, asserts that it is less than the
  length (an array's, or a slice's from the pointer it is behind),
  and is the place `a[_n]`; a move out of it is E0508, and borrowck
  takes any two elements of one array to overlap, as rustc does.
  Other indexing (`&a[1..3]`, `grid[(r, c)]`) is a call of
  `Index::index` or `IndexMut::index_mut`, which type checking chose
  by whether the place is used mutably, on a borrow of the base
  (unsized if type checking found the method on the slice an array
  unsizes to), and is the place `(*_r)` the call returns. An
  overloaded dereference is the same: `Deref::deref(&place)` or
  `DerefMut::deref_mut(&mut place)`, and the place `(*_r)`; its
  temporary (`LocalKind::Overloaded`) lets the borrow checker name what
  was dereferenced or indexed where rustc does ("cannot move out of
  dereference of `W`", "cannot borrow data in dereference of `W` as
  mutable" where it has no `DerefMut`).
  `[x; N]` is one rvalue, `Repeat`; `len` reads the length (`Len`), as
  a borrow of its receiver; an unsizing coercion is an `Unsize`
  rvalue. Drop glue drops an array's elements in a loop. Arrays'
  traits are `core::array`'s `impl<T, const N: usize>` blocks, like
  any others; `core`'s `Drop` impls (`array::IntoIter`'s) are built
  whether or not a call names them, as drop glue may call them.
  `core`'s `#[rustc_intrinsic]` functions (`core::intrinsics`: `read`,
  `write`, `uninit`, `is_copy`, `subslice`, ...) are what the borrow
  checker sees by their signatures; `mono` replaces their calls with
  MIR once types are known (a copy through a reference, nothing for
  `uninit`'s memory to be written, a constant for `is_copy`, a
  `Subslice` rvalue), so their bodies never run.
- `&&` and `||` branch, and reading a local copies it into a temporary,
  so `x + { x = 10; x }` adds the old `x`.
- A call to a function returning `!` has no successor block.
- Values are read from *places*, a local and a path of field indices
  and dereferences (`(*_1).0.2`), and each read is a copy or, for a type
  that is not `Copy` (asked of the trait solver, with the function's
  bounds, for structs and parameters), a move. `&place` makes a reference to a place, and
  a method call is a plain call whose first argument is the receiver,
  dereferenced and borrowed as type checking decided. A block's
  bindings get a `StorageDead` where it ends, including where `break`
  and `continue` leave it.
- Values are dropped (a `drop` terminator) where their scope ends:
  bindings at the end of their block, in reverse order, then
  parameters; temporaries at the end of their statement, of a block's
  tail expression (before the block's bindings, as in edition 2024) or
  of a condition, unless a `let` borrows them, which moves them to its
  block's scope; and a place before it is overwritten. `break`,
  `continue` and `return` drop what they leave. Only types that may need
  it are dropped: a struct with a `Drop` impl or such a field, and a
  type parameter that is not `Copy`. Tuples, structs and enums' variants are built whole by an aggregate rvalue;
  a pattern like `let (a, S { b, .. }) = t;` reads each binding's part of
  `t` directly, so it moves only those parts, as in rustc.
- An enum's fields are those of one variant, a *downcast* away
  (`(_1 as Some).0`), and which variant it holds is its discriminant,
  read by an rvalue. A pattern is a sequence of tests of the parts of
  the place matched that it looks at (a discriminant, a comparison with
  a literal or a range's ends), each going on or to where matching
  fails, and then its bindings, each assigned from its part of the
  place, or a reference to it. A test of a discriminant names the
  variant, since one that is a constant's is known only once constants
  are evaluated, which may run this very body; a unit variant cast to
  an integer (`E::A as i32`) is its discriminant, a literal or its
  constant plus the variants since, as in rustc. An or-pattern has a way of matching per
  alternative, each with its own bindings and the next alternative to
  resume at, so a guard that fails tries it. A `match` tests its arms in
  order; a guard reads the parts its arm would move instead of moving
  them, and runs before they are moved. `if let` and `let`-`else` are
  the same tests, with the scrutinee's temporaries and the bindings
  dropped before the `else` branch runs, as in edition 2024.
- A function item's value has no data: its type says which function
  it is (`Constant::FnItem`), so a call of one is a direct call. Coerced
  to a pointer, it is a constant (`Constant::Fn`), and a call through a
  pointer is a `CallIndirect` terminator.
- MIR is well-typed: every assignment's value has its place's type, and
  every call's arguments and result its callee's types, coercions being
  explicit rvalues or reborrows. Code generation trusts the types of
  places, so [`validate`](../crates/flux-mir/src/validate.rs) checks this
  of every body in debug builds, and of every corpus file that builds
  in `just corpus`.
- A static is a place behind a temporary that holds its address, as in
  rustc's MIR: `&T`, or `*mut T` for a `static mut`, so `X.a` is
  `(*_3).a`. Borrow checking sees it behind a pointer, and names it as
  rustc does ("cannot assign to immutable static item `X`"); constant
  evaluation reads it as its initial value.
- `&` of a constant expression (`&5`, `&[1, 2]`) is *promoted*, as in
  rustc: `Constant::Promoted`, a reference to a value in the body's
  `promoted` list, which lives forever. Constant evaluation gives a
  shared reference to a copy of what it borrows. A borrowed temporary
  dies (`StorageDead`) where its scope ends.
- `x?` moves `x` into a temporary, as rustc's `Try::branch(x)` takes
  it, and tests its variant: the `Some` or `Ok` value is its result;
  otherwise `_0` becomes `None`, or `Err` with the error passed through
  `From::from` (unless the types are the same), and the function
  returns, dropping what is in scope as `return` does.

Only reachable code is built: every function of the program, and the
functions of `core` that something calls or names as a value (a
function item passed on, `.all(u8::is_ascii_digit)`, whose shim calls
it once monomorphized, or a pointer). A generic function is built
and checked once, in terms of its parameters; its calls record their
generic arguments in terms of its own. `core`'s constants and
functions are built and borrow-checked once per process, from their
shared inference ([`library`](../crates/flux-mir/src/library.rs)), with
their closures, shims and what checking them found; each compilation
copies those it reaches, and checks only its own. A constant's value
is MIR too, which [`eval`](../crates/flux-mir/src/eval.rs) runs at
compile time, with
any `const fn` it calls, so constants support every expression form.
Division by zero is an error there (E0080, with rustc's messages), and
so is overflow in a constant's own initializer ("attempt to compute
`i32::MAX + 1_i32`, which would overflow"). A `const fn`'s arithmetic
wraps, as rustc compiles functions with flux's `-C overflow-checks=off`,
unless it is marked `#[rustc_inherit_overflow_checks]`, as `core`'s
`abs` and `pow` are: then it is checked where its caller's is. `core`'s
`#[lang = "panic"]` function (and `panic_display` of a `&str`) prints
its message and aborts at run time; evaluation reports a call of it as
rustc's "evaluation panicked", with its message, and never runs its
body, which `#[rustc_do_not_const_check]` exempts from the rules of
`const fn`s. Uses of a
constant refer to it with its generic arguments, and code generation
emits its value. The value of a trait's constant, or one of a generic
block, depends on its arguments: for them, it is the `impl` block's
constant or the trait's default (`traits::resolve_const`), which is
evaluated with the arguments passed on to the constants and `const fn`s
it uses. As in rustc, the constants evaluated are the free ones and
those that code without generic parameters names, with the arguments
it gives, whether that code is used or not; errors (E0080) are reported
at the constant that failed, and the lint below knows their values.
Discriminants written as expressions are evaluated before the other
constants, as rustc checks enums first, as far as each use needs, as in
rustc: a cast of a unit variant needs that variant's, but making a
value of the enum or running a body that matches on it needs them all,
so a discriminant that needs itself is a cycle (E0391), reported once,
at the discriminant it started from. Then the values of each enum are
checked for E0370 and E0081, and kept in `FileMir::discriminants` for
code generation and MIR dumps.
Those that generic code names are evaluated by code generation for the
instances it builds, so their errors come from `fluxc build` only, as
rustc reports them only in a full build; more than 128 constants deep
is rustc's "queries overflow the depth limit!".

[`lint`](../crates/flux-mir/src/lint.rs) reports what rustc's
deny-by-default `arithmetic_overflow` and `unconditional_panic` lints do,
even with overflow checks off: `let x: u8 = 255; x + 1` does not compile.
Like rustc's `KnownPanicsLint`, it propagates known values once through
the blocks in reverse postorder: a local assigned once keeps its value
everywhere, one assigned more often only in the block that assigned it,
and a borrowed one never has a known value. A negated literal is one
constant, as in rustc, so `-128i8` does not negate 128.

[`init`](../crates/flux-mir/src/init.rs) is the first piece of borrow
checking. It tracks *move paths*, each user local and every field path
into one that the body mentions, through three forward dataflow analyses:
which paths may be uninitialized, which may have been moved out of, and
which may have been assigned. Moving or assigning a path does the same to
every path below it. From these it reports, with rustc's wording, uses of
uninitialized bindings (E0381) and of moved or partially moved values
(E0382, once per set of moves, at the most specific use, as rustc
does), assignments to a field of a binding that is not fully
initialized or not `mut` (E0381, E0594), and assigning an immutable local
twice (E0384). Reading an enum's discriminant reads all of it. It runs
before drops are elaborated, as rustc's does, since elaboration reads
the discriminants of enums with fields moved out.

[`borrowck`](../crates/flux-mir/src/borrowck.rs) checks borrows with
rustc's non-lexical lifetimes. Each borrow is a *loan*, and
[`regions`](../crates/flux-mir/src/borrowck/regions.rs) infers its
region as rustc's NLL does: a region variable for every slot of every
local's type, each borrow, and each lifetime of each call's callee
(with fresh ones for its generic arguments' slots); outlives
constraints from subtyping at assignments, aggregates, calls and
returns (with each type's variance: `&mut T` invariant in `T`, a
struct's parameters as its fields use them), from reborrows (`&*r`
needs `r`'s region, up to the first shared reference) and from the
callee's bounds and implied requirements; and values over the body's
points (each statement and terminator), where each local is live (may
be read or dropped later). The constraint graph's strongly connected
components share values, computed bottom-up as interval sets. The
function's lifetime parameters and `'static` are *universal*: live
everywhere, with an end marker each; one whose value has another's
marker must outlive it, which the signature must say ("lifetime may
not live long enough", at the constraint rustc would blame, once per
lifetime; E0521 where a parameter's must be `'static` for a call).
A call's trait bounds (`Self: Tr` of a trait's method, then the
callee's own) are proven as rustc's borrow checker proves them: the
`impl` block chosen by types is matched to the bound's slots, which
equates a lifetime or type its header names twice, and with `'static`
one it names so; its lifetime bounds become constraints, and its own
bounds are proven in turn; so is `Copy` where a struct or enum is
copied out of a place. What the callee's bounds say associated
types are must be what they normalize to, lifetimes included, and in
the body, such an associated type has the bound's lifetimes. Callee
signatures' associated types are normalized with their `impl` blocks'
lifetimes; where a signature cannot be matched to the instance (an
associated type no block decides, a function pointer), what the call
returns is outlived by everything it is given. A loan is in scope from
where it is made at every point its region holds that is reachable
without leaving it or passing a write of the place it borrows (or a
place containing it), found per loan by a walk over runs of points.
Each read, move, assignment and borrow of a place is checked against
the loans in scope at its point of places that contain it or are
contained in it, so borrows of different fields never conflict, giving
rustc's E0499, E0502, E0503, E0505 and E0506. A method receiver's
`&mut` is two-phase: shared while the temporary holding it is live,
until the call, so `s.set(s.get())` is accepted, and mutable after;
as in rustc, one unsized to a slice for the call is not two-phase. A loan in scope where its local dies (a binding's or
borrowed temporary's `StorageDead`, a temporary's drop, or the
function's return for parameters and temporaries) is E0597 or E0716,
and E0515 when the constraint that makes it outlive the function is
the return value's. The pass also reports `&mut` borrows of non-`mut`
bindings and anything written or mutably borrowed behind a `&`
(E0596, E0594), and moves out of a reference (E0507) or of a field of
a struct with a `Drop` impl (E0509), which moves nothing, so the value
is not also "moved" for `init`. A closure's body is checked before its
creator's: each lifetime of what it captures, its parameters and its
result is a universal region of its own, and how they must relate
becomes its *requirements*, which its creator adds where it makes the
closure (between what it captures) and where it calls it. A closure
passed to a generic function is called there as the callee's bounds
say: proving a `Fn`-family bound on it (the call's own, or an `impl`
block's, `F: FnMut(I::Item) -> B` of `Map<I, F>`'s) relates what it
requires of its parameters' lifetimes to the bound's parameter types,
whose own references (`&T` in `F: Fn(&T)`) are higher-ranked, so
nothing else may outlive them or they it; and its `Output` normalizes
to new regions that what its body returns outlives, which binds `B`
for normalizing `<Map<I, F> as Iterator>::Item`. Where no bound says,
what it returns is outlived by everything the call is given. In a closure's
body, what it captures is a field of `self`, through the reference it
captured unless by value, and is named and checked as the captured
variable (E0594 and E0596 for an `Fn` closure's, E0507 for moves out
of an `FnMut` closure's). A constant's value is `'static`, while the
temporaries in it live forever. An opaque type's region slots are the
lifetimes it captures, then its arguments'; it is invariant in all of
them, and a caller's value of it keeps them live. In its function's
body, its hidden type's slots are new variables, each of which must
outlive one of the lifetimes it captures (`'static` if none), the
least that what flows into it allows, or all of its `+ 'a` bounds, as
rustc's member constraints say; one of the function's lifetimes it
does not capture flowing into it is E0700, and what its bounds say
associated types are (`Item = &'a T`) bounds the hidden type's (or,
where that cannot be told, all of its lifetimes). A capture's loan
escaping that way is E0373. A trait's `impl` block's methods are
checked against the trait's signatures the same way, with the trait
method's lifetimes universal: they may ask no more of them.

[`drops`](../crates/flux-mir/src/drops.rs) then *elaborates* the drops, as
rustc's `ElaborateDrops` does: with `init`'s analysis over the dropped
locals, where a drop moves out of its place, and a fourth bit for
whether a path holds a value now, each drop of a value moved out on
every path goes; one of a value initialized on every path stays; one of
a value moved out on some paths only is guarded by a *drop flag*, a
`bool` set where the path is assigned and cleared where it is moved out
of, dropped, or goes out of scope; and a struct or tuple with some fields
moved out is dropped field by field, each the same way (a struct with a
`Drop` impl cannot be, by E0509). An enum with fields of a variant moved
out drops the fields of each variant if it holds that variant. A
`Box` (`#[lang = "owned_box"]`) is dereferenced by its own projection,
`ProjectionElem::BoxDeref`, which type checking's autoderef and `*b`
make as rustc's built-in box dereference: not behind a pointer to the
borrow checker and `init` (its contents are owned, moved out of and
mutable as a field is, and have move paths), and to code generation
the pointer in the box. A box whose contents are moved out of, wholly
or in part, drops what is left of them, then its field, `alloc`'s
`Unique`, whose `Drop` frees the memory, but not its own `Drop`,
which drops the contents. `core`'s `drop_in_place`, `size_of_val` and
`align_of_val` intrinsics are expanded by `mono` for sized types, slices
(a loop of drops; the length times the element's size) and `str`, and
left to code generation for trait objects, which reads the vtable's
words: its drop function (`ptr::drop_in_place`'s instance for the
type, collected where the vtable is made, or null), size and
alignment. In a constant or `const fn`, a drop
that may find a value, even part of one, is E0493, as rustc checks
before elaborating: `Drop` impls cannot run at compile time.

Two last steps shrink the blocks. [`switches`](../crates/flux-mir/src/switches.rs)
joins the discriminant tests that the arms of a `match` make one after
another into one switch, and skips tests whose result is known.
`drops::share_exits` joins the ends of a function's exits that drop the
same locals.

An index that is a literal below the length of an array has no bounds check,
which rustc also leaves out of its debug builds.

### Inlining in the built-in libraries

A library function is often one line that calls another: `Vec::push` goes
through `len`, `as_mut_ptr`, `NonNull::as_ptr` and `ptr::write`. A debug
build runs no optimizer, so every one of them would be a call at run time.
[`inline`](../crates/flux-mir/src/inline.rs) replaces calls of small library
functions by their bodies, in two places:

- `fluxc build-builtins` inlines the libraries' generic bodies into each
  other after their checks, callees first, which replaces about 17,000 calls.
  The suite holds both forms of each function that changed. A debug build
  reads, substitutes and compiles the second form.
- In a debug build, lowering inlines the smallest library functions into
  each instance. Types are known there, so trait method calls resolve that
  the generic bodies left open. The program's own functions are never
  inlined, so they keep their symbols and frames.

[`simplify`](../crates/flux-mir/src/simplify.rs) then cleans each changed body:
it reads copied locals, constants and borrowed places directly, takes the
known side of a test, joins blocks, and removes assignments nobody reads. A
local is read through only if it is assigned once and that assignment comes
before every use on every path.

Optimized builds read the functions as written. keel's inliner goes by the size
of a function, so in a program that hashes it left SipHash's larger, already
inlined functions as calls, and the program took 47% longer.
`FileMir::inline_builtins` selects the form where MIR enters code generation,
so `flux check` and constant evaluation always read the functions as written.
With a native object in the suite (`build-builtins --native-object`), debug
builds do too: the object keeps its statics to itself, so a function that names
one has to run there.

Lowering for an optimized build still rewrites one kind of function, the
comparisons: those that take references and return a `bool` or an `Ordering`.
Their small callees and closures are inlined. If only reads, comparisons and
branches are left, [`comparison`](../crates/flux-mir/src/comparison.rs) reads
the numbers behind the parameters before the first branch, and
[`decide`](../crates/flux-mir/src/decide.rs) writes a `bool` result as one
expression of `&`, `|` and `!`. The type of a reference says that what it points
to can be read at any time, unless it holds a cell. keel's IR does not say so,
and it kept a branch for each field, which random data makes unpredictable.
Up to 16 values are read this way, which is two structs of eight fields.
The order of two enums also reads their variants first, and the numbers in all
variants: their bytes are there whichever variant a value has. A `bool`, `char`
or reference in a variant is read only behind the test of the variant, and the
whole function keeps its branches then. So does `==` of enums with fields,
because the variants mostly tell two values apart.
A function inlined here comes from a library, is generic, derived or
`#[inline]`, or is a closure, so that an edit of an ordinary function changes no
other function's code.

Inlining must not be visible. Inlined code has the position of the call it
replaces, so `#[track_caller]` works as before, and a function that can panic
at a position of its own is not inlined where that position would be lost.
`#[inline(never)]`, `#[cold]`, intrinsic and `#[lang]` functions stay calls.
Staging type-checks every changed body and keeps the original if the
new one fails.

## Code generation

[`flux-codegen`](../crates/flux-codegen/src/lib.rs) does everything after
MIR in-process with [keel](https://github.com/hxyulin/keel): MIR to keel
IR, keel's optimizer (`-O` runs its full pipeline), keel's code generator
and assembler to a native object, and keel's linker to a signed
executable. No C compiler or system linker is involved.

The exception table of a function holds LEB128 distances between labels, whose
widths depend on their values. keel's assembler assembles a whole object again
until they settle. [`leb`](../crates/flux-codegen/src/leb.rs) works them out for
each function first, where every size is known, so one pass is enough. A function
with assembly text is left to the assembler.

- Each MIR local becomes keel variables, one per scalar *leaf* of its
  type in field order (a `(i32, (bool, u64))` is three), and keel's
  `FunctionBuilder` builds SSA form, so MIR's temporaries and whole
  aggregate copies cost nothing. A field is a range of its local's
  leaves.
- A local that is borrowed lives in a stack slot instead, and so does
  whatever a pointer points to: reading or writing a place there loads
  or stores each leaf at its offset. Values in memory are laid out as
  rustc lays them out ([`layout`](../crates/flux-mir/src/layout.rs),
  rustc's `rustc_abi::layout` for aarch64), so `size_of` and memory
  written through raw pointers agree with rustc: a struct's, tuple's
  or closure's fields reordered by alignment, the field with the
  largest niche (its invalid values: a reference's null, a `bool`'s 2
  to 255) first in its group, unless `#[repr(C)]`, and a tuple's last
  element left last; an enum tagged, its tag the smallest integer that
  holds its discriminants (or its `repr`'s), widened to the alignment
  of the variants' first fields, or niche-filling, its largest
  variant's fields with the others told apart by values of their
  largest niche (`Option<&T>` is one pointer), whichever is smaller;
  an enum with one variant that may hold a value laid out as a struct.
  `NonNull` (`#[lang = "non_null"]`) has a null niche and `MaybeUninit`
  none.
- A value that contains an array is indexed at run time, so it lives
  in memory whatever happens to it: its locals are stack slots, its
  value is the address of one, copied where it is assigned (with loads
  and stores up to 128 bytes, else `memmove`), it is passed to a
  function as that address (the callee copies it) and returned through
  `sret` memory laid out as the value is. So does an enum of several
  variants whose fields and discriminant are more than 12 leaves
  together, and whatever contains one. A temporary of a memory
  type moved whole into an aggregate is stored in that aggregate's
  field, so it is built there. An element is at its index times its
  size. A reference to a
  slice is two leaves, the address of the first element and the
  length, which an unsizing coercion adds to a reference to an array
  and `len` and bounds checks read.
- An enum's leaves are its discriminant, of its `repr` type, then leaves
  that its variants share. Only the variant it holds means anything, so
  each variant's leaves, next to each other in field order, take the
  place of another's where their types agree
  ([`enum_leaves`](../crates/flux-codegen/src/lower/enum_leaves.rs)): a
  `Result<(u64, u32), u32>` is its discriminant, a `u64` and a `u32`.
  Where variants also share a leaf's offset in memory, a load reads it
  once, and otherwise the discriminant selects one of two. A store writes
  each leaf at its offset whatever the variant, if each has one and none
  overlap, since what a variant does not use is padding to it. Otherwise
  a `switch` picks the fields to store. The tag comes last. A load decodes
  the tag, extending a direct one, and comparing a niche with the values
  the other variants have in it. `size_of::<T>()` and `align_of::<T>()`
  (`core`'s intrinsics) are constants from the layout once `T` is
  known, also in constant evaluation. CStr references carry a data pointer
  and a byte length including NUL, with the same layout and reference niche
  as a byte-slice reference.
- Aggregates are passed as one argument per leaf. keel functions return
  at most one value, so a function returning two or more leaves returns
  them through an `sret` pointer to a C struct of the leaves in the
  caller's frame; keel returns small ones in registers.
- `bool` is an `i8` holding 0 or 1, a `char` an `i32` holding its code
  point, compared and extended as unsigned; `()` and `!` have no value and
  disappear from signatures. Narrow integers are extended by signedness
  at calls, as Apple's arm64 ABI requires of C callers.
- keel takes shift amounts modulo the width, which is exactly Rust's
  masked shift; the amount is converted to the shifted value's type.
- Pointers, including `&CStr`, are keel `ptr`s. Each distinct C string
  becomes a module-local, read-only data object ending in a NUL byte,
  and each static a data object holding its evaluated initial value,
  laid out as in memory, writable only for a `static mut`. A reference
  in a constant's value, and a promoted constant, points to a read-only
  data object of what it borrows, shared by identical ones; inside a
  static's data, the linker fills in its address. A string or byte
  string literal is such a promoted constant, its bytes, and a `&str`
  two leaves as a reference to a slice is. A cast between pointers is
  no instruction (one to a thin pointer drops the length), and one
  between a pointer and an integer `PtrToInt` or `IntToPtr` with the
  integer extended or truncated to 64 bits.
- A function pointer is a keel `ptr`, a function's `symbol_addr`, and
  a call through one keel's `call_indirect` with C's convention. Since
  keel allows `cc(fast)` for direct calls only, monomorphization
  collects the instances whose address is taken, and those use C's
  convention everywhere.
- A pointer to a trait object is two leaves: the address of the
  value and that of its type's vtable
  ([`vtable`](../crates/flux-mir/src/vtable.rs)), a read-only data
  object of the drop function (`core::ptr::drop_in_place::<T>` where
  dropping a `T` runs code, else empty), size and alignment, the
  addresses of its supertraits' vtables, then each method of the trait
  and its supertraits, the type's `impl` block's or the provided one
  (empty for one with `where Self: Sized`). Unsizing to a trait object
  emits the vtable, once per type and object; upcasting loads the
  supertrait's from the object's. Struct tails retain the enclosing allocation's
  base address and the terminal object's vtable. Dynamic size, alignment and
  field offsets fold the enclosing prefixes around that terminal layout.
  A call of a trait's method whose
  `Self` is a trait object is a *virtual call*: it loads the method
  from its slot and calls it through the pointer, passing the receiver
  as the value's address alone, as the method's `&self` takes it.
  `mono` collects the methods of each vtable a body makes as instances
  whose address is taken, which use C's convention, and does not
  collect virtual calls' callees; a body that makes a trait object
  reaches every method of its trait and supertraits, so that `core`'s
  are type-checked and built.
- Calls to C-variadic functions use a variadic keel signature, which
  gives the platform's convention (on Apple arm64, variadic arguments go
  on the stack).
- Rust functions get mangled symbols from their whole path
  (`_ZN3fib3fibE`, `_ZN4core3num3i323absE` for `core::num::i32::abs`), so
  they cannot collide with C names or each other. The C `main` is a wrapper that calls the Rust
  `main`, then `core::io::flush_stdout` (std's runtime writes out
  what stdout holds as `main` returns), and returns 0.
- A `#[track_caller]` function takes a pointer to a
  `core::panic::Location` after its parameters. A pointer's signature has
  no room for it, so pointers name a second copy of the function, its
  symbol followed by `.__flux_reify`, which is located at its definition.
  Every direct call passes the location: the caller's own, if the caller takes one, else a
  read-only data object of the call's file, line and column, counted
  in characters as rustc counts them. Which function a call reaches is
  known only once it is resolved for its instance, so code generation
  decides, as rustc's does. A method call is located at its name
  (`Body::fn_spans`), an overloaded index at its `[`, other calls at
  their start. The `caller_location` intrinsic, which
  `Location::caller` calls, is that pointer. A failed MIR assertion
  calls `core::panicking`'s function for its message
  (`panic_bounds_check` with the index and length,
  `panic_const_div_by_zero`, ...), which the collector and type
  checking always reach (`flux_ty::core_roots`), at the assertion.

### Formatting

[`core::fmt`](../library/core/src/fmt.rs) is rustc's design: a
`Formatter` holds its options (`flags` with the fill character in its
low bits, `width` and `precision`, as rustc's) and a `&mut dyn Write`,
and the builders take `&dyn Debug`. An `rt::Argument` is a value's address and
the function that formats a `T` there with the trait the placeholder
names (`display_at::<T>`). `fmt::write` walks the pieces and
placeholders, giving each value a formatter with its options, and the
`{:#?}` builders write nested values through a `Formatter` over a
`PadAdapter`, which indents. [`core::io`](../library/core/src/io.rs)
writes to file descriptors 1 and 2 through C's `write`, buffering
stdout by lines in a `static mut` as std's `LineWriter` does, and
prints panics as std's default hook does, with the thread id from
`pthread_threadid_np`. Once `alloc` lands, `String` can implement
`Write`, which `format!` and `to_string` need.

Generic functions are *monomorphized*:
[`mono`](../crates/flux-mir/src/mono.rs) collects the instances the
program needs, starting from `main` and following calls (so, as in
rustc, a function nothing calls is not built), with each call's arguments substituted by its caller's,
as rustc's collector does; one more than 128 calls deep is rustc's
"reached the recursion limit" error (`f::<(T, i32)>` calling itself).
Each instance is a copy of the function's MIR with its arguments
substituted and its drops expanded into *drop glue*, a call of
`Drop::drop` with a borrow of each part of the value whose type has a
`Drop` impl, the struct before its fields and fields in order, and for
an enum the fields of the variant it holds, which it tests (the
collector follows these calls too). Glue that makes more than two calls is not
repeated at each drop: it is in the instance of `core::ptr::drop_in_place` for the
type, and the drop calls that. An instance is compiled like any other function, and its symbol is the
function's with a hash of the arguments as the last segment, as in
rustc's legacy mangling. A call of a trait's method stays one in MIR;
once its types are known, `traits::resolve_instance` makes it a call of
the method of the `impl` block for them, or of the trait's provided
method with `Self` substituted, as rustc's `Instance::resolve` does.
A closure's body is MIR of its own (`FileMir::closures`), built from
its expression as the method of its kind's trait, `call(&self, args)`
with the arguments as one tuple, generic in its owner's parameters,
with *shims* for the traits beyond its kind (`call_once` of an `Fn`
closure borrows it, calls `call`, and drops it); a call of
`Fn::call::<C, A>` for a closure type `C` is its body, substituted with
the arguments `C` holds (`FileMir::instance_body`). In its body, a
place outside it is found in what it captures with the dereferences
that use it adds: `|| r.get()` captures `*r`, so its receiver is the
capture itself, never `r`, and the same holds for autoderef in
fields, indices and `len`, reborrows, and patterns, which resolve a
scrutinee the closure captures only parts of as they go into it. A
closure is an aggregate of what it captures, so code generation needs
nothing new for it. Code type checking rules out (a local neither
declared nor captured, a call of a value that is not callable) is
lowered to `unreachable` and recorded in `Body::bugs`, and so is a
local whose type is an error (`Ty::has_error`), which only a reported
error may make; monomorphization likewise refuses an instance whose
generic arguments are errors or parameters. Bodies without
errors of their own reach it where others have some, such as a call
of what a failed import should have brought, and those programs are
never compiled; in a program without errors it is a bug in flux, on
which `build_file` panics in debug builds and reports an error in
release builds, and the corpus test fails. Function items and pointers get shims that call them, and a
closure that captures nothing becomes a pointer to its `call_once`,
whose arguments are those of the pointer's signature, leaf for
leaf.

Only arm64 macOS can link so far: Linux needs glibc's startup objects
passed to keel's ELF linker.

### Compilation timings

`fluxc build/run`, `flux package build/run` and `flux build` accept
`--timings`. Reports go to stderr, including reached scopes on ordinary
failures. Disabled timing performs no clock reads or phase-record allocations.
For a package graph, `flux build` first prints the wall time from planning
through native host preparation, then the graph compilation's report.

`compile scoped elapsed` covers the compilation driver, diagnostics and
compile-local destruction. For packages, `package compile scoped elapsed`
also covers planning, output-directory setup and printing the inner report,
but ends before running the program or destroying the returned package plan.
CLI parsing, request construction, final driver error formatting, the scope's
own report and process/global teardown remain outside these boundaries.
These are scoped wall durations, not sums of phases or full process times.

Planning includes nested manifest loading and validation for each source crate.
Root and dependency loading scopes do not cover all parsing: HIR lowering also loads module files. Type checking includes constant
evaluation; MIR construction and checking share one scope. The inclusive
`mono + keel lowering` scope splits into mono collection (reachability and
instance discovery), body substitution and MIR validation, each summed over
all instances, and the remaining keel lowering. The inclusive backend scope contains verification,
optimization, native code generation and assembly. Those child scopes measure
the named calls and can exclude surrounding error formatting and destruction.
Linking includes SDK discovery, output writing and signing. Never add nested
scopes together or label an unmeasured remainder as manifest-loading time.

Unreached backend scopes are absent on failures; abrupt aborts need not produce
a complete report. Compiler latency, generated-program performance and Rust
build-cache timings are separate measurements.

## Names and memory

Identifiers will be stored as [`Symbol`](../crates/flux-intern/src/lib.rs)s:
4-byte handles into one process-wide interner, so names compare and hash
as integers and each distinct name is stored once. Interning checks a
64 KiB cache owned by the calling thread before a sharded table (128
shards with read-write locks), because a few names (`self`, `T`, `new`)
dominate and would otherwise make every thread queue on the same shard.
Resolving a symbol to its string takes no lock. Keywords, primitive types
and common names are interned first, so `kw::Fn` and `sym::u8` are
constants.

IRs will live in [`Arena<T>`](../crates/flux-arena/src/typed.rs)s and refer
to each other by `Idx<T>`, a typed 32-bit index: no lifetimes, half the
size of a pointer, and still valid after the arena moves to another
thread or is cached. `DroplessArena` bump-allocates strings, byte strings
and other `Copy` data that is freed all at once.

The two crates hold all of flux's `unsafe` code. Every `unsafe` block
states why it is sound (enforced by clippy), and `just miri` runs their
tests under Miri, which checks for undefined behavior including data
races.

## Performance

`just bench <dir>` parses every `.rs` file under a directory from memory
and reports each phase. On the local crates.io cache (57,451 files,
1.07 GiB) on an Apple M5 Max:

| Phase | ns/token | Share |
| --- | --- | --- |
| Lex | 5.9 | 33% |
| Build parser input | 1.2 | 7% |
| Parse | 5.2 | 29% |
| Build tree | 5.5 | 31% |

That is about 210 MiB/s on one thread and 2.9 GiB/s on 18 (files are
independent). Rowan trees took 24.4 ns/token to build, about 100 MiB/s
overall. Trees take 5.3 times the size of the source, text included,
mostly for nodes (0.69 per token, trivia included).

Interning all 52.6M identifiers and lifetimes (938K distinct) takes
12 ns/name on one thread, and 74 ms in total on 18.

The embedded libraries' work is done once per process: their front end
(parsing, item tree, constants, signatures), and the inference, MIR and
checks of the bodies a program reaches. An empty program reaches about
3,150 of their 7,050 functions, through their `Drop` impls, the
runtime's lang functions and the trait methods those call. In a release
build on the same machine, its first compilation in a process takes
500 to 600 ms, nearly all of it that work. Each later one, as in the
test suites, copies what it reaches and takes about 15 ms: 5 ms of type
checking and 8 ms of MIR. A single `fluxc build` still does the
libraries' work once.

### Hashbrown release benchmarks

The 2026-11-25 comparison ran on an Apple M5 Max with AArch64 Darwin.
Both probes used locked hashbrown 0.17.2 with default features. Each
iteration allocates a map for 4,096 keys, inserts them in input order and
looks them up in reverse order. The default probe uses hashbrown's
default hasher. The fixed probe uses the same deterministic hasher
implementation in both compilers.

The prior Flux build includes the NEON and slice optimizations in
`39ff6c4e`. The measured Flux changes are in `76924daf`, using Keel
`ee0a6c4b`. Both toolchains built offline in release mode with eight jobs,
panic abort, debug assertions off and overflow checks off.

| Hasher | Prior Flux cycles relative to Cargo | Flux cycles relative to Cargo | 95% CI | Cargo linked text | Prior Flux linked text | Flux linked text |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Default | 8.27× | **2.96×** | 2.94–2.99× | 226,088 B | 80,056 B | 66,820 B |
| Fixed | 4.92× | **2.81×** | 2.79–2.83× | 225,128 B | 74,208 B | 62,212 B |

Cycles are paired median ratios from 13 interleaved rounds with randomized
execution order. Each binary runs one warm-up iteration before the repeated
workload. macOS `time -l` captures process cycle counts, including startup
and warm-up. Confidence limits use order statistics on the paired ratios.
A byte-identical copy of the prior Flux executable served as a timing control.
All measured executables returned the same lookup value and checksum within
each round. Linked text is the Mach-O `__text` section size.

| Hasher | Cargo clean build | Prior Flux clean build | Flux clean build |
| --- | ---: | ---: | ---: |
| Default | 0.567 s | 0.531 s | 0.604 s |
| Fixed | 0.566 s | 0.531 s | 0.609 s |

Clean build times are medians of three interleaved rounds using fresh build
directories and the same cached dependency sources.

Optimized native objects on arm64 macOS can inline bounded Rust dependency
bodies from retained MIR: of `core`, generic, derived and `#[inline]` functions
up to 128 blocks, 256 locals and 1,024 statements, and of others up to 20 blocks
and 20 statements. A body with inline assembly qualifies if the assembly only
computes registers from registers and has no label. Private copies preserve the
original symbol for address-taking. Flux resolves indirect calls when the referenced local,
immutable table slot and exact call signature are known. Keel then inlines
small callees and simplifies the resulting control flow. Flux also replaces
truncated and shifted 128-bit products of widened 64-bit operands with the
corresponding low- and high-half multiplies, so the default hasher avoids
materializing the wide intermediates. The regression suite covers integer
boundary values, native ABI, and hash-table collisions, growth and removal.

Optimized arm64 code lets values live in x0 to x7 between calls
(`CallSiteAllocator`) and orders instructions by register pressure, as keel's own
`-O3` does. Elsewhere the allocator is keel's `Full` tier.

## Testing

| Test | Checks |
| --- | --- |
| `lexer.rs` unit tests | Token boundaries for each literal and punctuation form |
| `tests/parser.rs` `ok_fixtures`, `err_fixtures` | Snapshot trees in `tests/data/parser`; `ok/` has no errors, `err/` has some |
| `tests/parser.rs` `prefixes_parse_losslessly` | No panics, well-formed trees and exact round-trips on every prefix of every fixture |
| `tests/parser.rs` `workspace_sources_parse_without_errors` | flux parses its own sources |
| `tests/corpus.rs` (opt-in) | No panics or malformed trees over a directory, with an error summary |
| `flux-arena`, `flux-intern` unit tests | Allocation, alignment, threads; also run under Miri |
| `flux-hir` `tests/hir.rs` | Snapshot HIR for `tests/data/{ok,err}`; lowering never panics on any parser fixture prefix |
| `flux-ty` `tests/ty.rs` | Snapshot types and diagnostics for `tests/data/{ok,err}`; `main` rules; `core` is clean; signatures resolved after `core`'s shared ones match resolving everything; never panics |
| `flux-mir` `tests/mir.rs` | Snapshot MIR and initialization errors for `tests/data/{ok,err}` |
| `flux-cli` `tests/run.rs` | Every program in `tests/run`, built with rustc and with flux (with and without `-O`), produces the same output, panic messages and exit status |

The runtime harness also compiles the compiler's own choice-tape
(`flux-difftest/src/rng.rs`) and dataflow bitset (`flux-mir/src/bitset.rs`)
and interval-set (`flux-mir/src/interval.rs`) implementations, plus
`flux-syntax/src/syntax_kind.rs`, with both compilers. It embeds the current source files
as modules alongside `tests/run/support/compiler_internals.rs`, which
exercises random draws, replay, bit updates, unions, word boundaries and
interval lookups, keyword hashing and promoted composite-token slices.
Run `just selfhost-subset` for this test alone.
This is executable coverage of compiler components; full self-compilation
still needs more language and library support; see
[the milestone plan](SELF_HOSTING.md).

Native library reachability inspects symbolic function bodies at their identity
parameters. Each invocation first contributes its instantiated callback bounds,
including owner and inherited bounds. These contracts retain private native
implementations without enumerating every generic adapter combination. Closed
instances keep precise dispatch. A finite ownership-effect summary propagates
which generic parameters can be dropped across direct call edges; type-only
arguments and borrowed parameters do not become unconditional drop roots.
An executable needs no such walk. Its roots are `main` and the statics, and
mono collection finds the rest.

Callable trait objects may carry a function-pointer region recipe beside their
principal type arguments and output equality. The recipe distinguishes bound
input lifetimes from captures. Coercion instantiates it against the occurrence's
rows rather than treating captured inputs as newly quantified lifetimes. FLIB
serializes this recipe and the associated-output constraint metadata.

Rigid proof contexts reuse completed normalizations with the projection guard as
part of the key. Recursion cuts prevent caching answers that depend on their
caller. The cache lasts for one immutable context. Normalized trait arguments
retain the original membership receiver. Signature impl evidence uses original
memberships. Projection inputs written in bounds preserve a parameter's original
trait arguments while allowing receiver projections to normalize.
