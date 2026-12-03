# Flux's standard library

This embedded crate provides platform services and reexports facilities from
Flux's core and alloc. Imports such as
`use std::fmt`, `use std::iter::FusedIterator`, `use std::ops::Index`,
`use std::mem`, and `use std::vec::Vec` name the original definitions;
types and trait implementations retain their core/alloc identity.

## Auditing the public API

Use Python 3.11 or newer and a Rust toolchain with `rust-src` and the target's
standard library installed. Run the Flux inventory on the same native target.

```sh
python3 scripts/std_api.py snapshot --output out/std-api/rustc
cargo run --quiet -p flux-hir --example std_api > out/std-api/flux.tsv
target=$(head -n 1 out/std-api/flux.tsv)
python3 scripts/std_api.py compare --signatures \
  --snapshot "out/std-api/rustc/$target/surface.json" \
  --flux-surface out/std-api/flux.tsv --output out/std-api/gaps.json
```

The snapshot records the exact rustc release and commit, raw rustdoc JSON,
and a path index for stable and feature-gated API declarations. Use `--target`
to capture a specific target. The comparison matches names and declaration kinds
after checking imports against rustc, including stable items exposed through
unstable modules. The optional `--signatures` flag
checks arity, safety, constness, asyncness, variadic status and ABI. The raw
files retain parameter and result types, generic bounds and trait implementations.

To check public trait implementations, use the snapshot and a native `fluxc`
from the same target.

```sh
python3 scripts/std_api.py probe-traits \
  --snapshot "out/std-api/rustc/$target/surface.json" \
  --flux target/debug/fluxc --output out/std-api/trait-probes
```

The probe substitutes concrete arguments into rustdoc's implementations of
public traits for public structs, enums, unions and primitives. It type-checks each
rustc-accepted obligation in Flux and records the differences. This samples
generic implementations at one concrete instantiation.
Use `probe-traits --negative` with a separate output directory to sample
rustdoc's negative implementations, including absent `Send`, `Sync` and
unwind-safety traits.

```sh
python3 scripts/std_api.py probe-functions \
  --snapshot "out/std-api/rustc/$target/surface.json" \
  --flux target/debug/fluxc --output out/std-api/function-probes
```

Function probes compare parameter and result types by coercing functions and
inherent methods to pointers. They cover renderable signatures with concrete
types, sample generic parameters with `i32` and `2`, and use `'static` for
lifetime arguments. The declaration comparison above checks safety separately.

The Rust 1.100.0 snapshot for `aarch64-apple-darwin` contains 11,887 stable
paths. Flux matches all 11,887 paths by name and declaration kind. All 9,722
function paths also match on the declaration fields listed above. The probes
cover 6,961 concrete function type checks, 9,166 positive trait checks and 124
negative trait checks. The native test harness compares representative API
behavior against the same rustc.

The Rust 1.100.0 `x86_64-unknown-linux-gnu` snapshot records 14,134 stable
paths. Flux matches all 14,134 paths and all 11,950 function declarations on
the fields checked above. The probes cover 8,689 concrete function type
checks, 8,405 positive trait checks and 122 negative trait checks. Native x86
tests compile the target-feature cases and execute the cases supported by
the host CPU.

`hint::black_box` preserves its input during constant evaluation and passes
its storage through an optimization barrier in native code. `hint::spin_loop`
emits ISB on AArch64 and PAUSE on x86-64.

## Implemented facilities

The root exposes core's `any`, `arch`, `array`, `ascii`, `cell`, `char`, `clone`, `cmp`,
`convert`, `default`, `error`, `ffi`, `hash`, `hint`, `iter`, `marker`, `mem`, `num`,
`ops`, `option`, `ptr`, `result`, `slice` and `str`, and alloc's
`alloc`, `borrow`, `boxed`, `fmt`, `prelude`, `string` and `vec`. `cell` includes
`Cell` and `RefCell` implementations, including borrow guards over supported slice and str targets.
`OnceCell<T>` supplies const `new`, `get`, `get_mut`, `set`, `get_or_init`, `take`,
`into_inner`, Default, Clone, From and Debug. It is unsynchronized, Send when its
payload is Send, and never Sync. Reentrant initialization panics.
Native unwind tests verify retry after an initializer panics without filling the cell.
`Backtrace` captures native thread frames on macOS and GNU/Linux. It resolves
symbols through the system loader when formatted. Symbol availability depends
on the executable and loaded libraries. Formatting currently omits source
files, line numbers and Rust symbol demangling. The default panic hook prints
the stack when `RUST_BACKTRACE` requests it.
`env::current_dir` returns a byte-preserving Unix PathBuf or an OS error and grows
its buffer for long paths. It does not read the PWD environment variable.
`std::arch` re-exports core's target-specific types and intrinsics.
The AArch64 feature detection macro accepts the 42 stable spellings in Rust
1.100.0. Native comparisons cover all 42 on arm64 macOS.
`num` provides nonzero integer types with zero niches for the corresponding
Option layouts.
`any::type_name<T: ?Sized>() -> &'static str` is
emitted as a static diagnostic string after type substitution, using Flux's
diagnostic printer. Paths may be omitted; names are not unique and do not
promise rustc's spelling. This follows the diagnostic-only
[Rust API contract](https://doc.rust-lang.org/std/any/fn.type_name.html).
The function is not callable in constants. `TypeId::of` uses opaque structural
identities shared by constant evaluation and generated code. IDs are local to
the compiled graph; their bits and order do not match rustc's external ABI.
`Any` supports checked shared/mutable downcasts, with represented Send/Sync
object bounds. `Arc<dyn Any + Send + Sync>::downcast` transfers the existing
allocation and preserves its reference counts. `type_name_of_val` describes the
static type of its argument.

`collections` reexports BTreeMap, BTreeSet, BinaryHeap, LinkedList, VecDeque and
`TryReserveError` from alloc. Vec's `try_reserve` and `try_reserve_exact` return capacity or
allocation errors without changing existing elements when reservation fails.
BTreeMap supports balanced removal with slot reuse, ordered keys/values,
borrowed and mutable range iteration, entry insertion/mutation, collection from
iterators and equality.
`HashMap<K, V, S>` and `HashSet<T, S>` supply probing storage, borrowed lookup,
removal, entries, iteration and ownership traits. Their default `RandomState`
obtains keys from the operating system; clones preserve those keys.
`std::hash::DefaultHasher` supplies streaming SipHash-1-3. Its algorithm is an
implementation detail. Custom build hashers remain supported. Vec,
String and Box remain available at their usual module paths and through the
standard prelude. VecDeque uses a RawVec-backed ring, including ZST capacity and
owned-element drop checking. Printing macros and alloc's formatting macro also have real std
reexports so explicit imports work in no_std libraries that opt into std.

Cow supports borrowed/owned comparisons and owned Vec-to-slice conversion.
`Result::transpose` and `Result<&T, E>::cloned` preserve moved errors and values.
Error values convert to
`Box<dyn Error + 'a>` while retaining the source lifetime. String implements
`AsRef<str>`, and `str::trim_ascii` removes only ASCII whitespace.

Slices provide checked splitting, tuple-bound indexing, separator splitting,
prefix stripping, sorted checks and pointer ranges. Constant evaluation can
split and mutate a slice backed by live local storage. Cached-key
sorting preserves equal-key order and owns its temporary keys. Mutable slice
iterators expose only their remaining disjoint elements, and Vec's owning
iterators support remaining views, Clone and Debug. Vec also supports
`retain_mut` with cleanup when a predicate or removed value's destructor panics.

`thread` exposes `panicking() -> bool` and native `LocalKey` storage through
`thread_local!`. Initializers run once per thread, and POSIX thread-exit
destructors mark a key inaccessible before dropping its value. `with` and
`try_with` prevent callback references from escaping. Cell keys support
`get`, `set`, `replace`, `take` and `update`. RefCell keys support `take` and
`replace`, along with `with_borrow` and `with_borrow_mut` for dynamically
checked borrows.
Explicit, imported and qualified std macro paths are supported. The panic
runtime exposes hooks and reports panic state through `thread::panicking()`.
`thread::scope` creates real pthread-backed workers with borrowed closures.
Scope exit joins outstanding handles and nested workers. Consuming `join`
returns the worker result. Native comparison tests exercise scope cleanup.
`thread::spawn` owns
`Send + 'static` closures and results; dropping its handle detaches the worker, while
consuming `join` returns the result. Scoped and unscoped join use the standard
thread Result type when unwinding is enabled. `panic::catch_unwind` catches
unwinding panics. Panics abort the process in abort mode.
`thread::available_parallelism`
counts the CPUs in the affinity mask on Linux (`sched_getaffinity`) and the
online CPUs on macOS (`sysconf`); unlike Rust's std, it ignores cgroup quotas.

`sync::mpsc` supplies unbounded channels, bounded channels and zero-capacity
rendezvous channels using native mutexes and condition variables. Blocking,
nonblocking and timed receives preserve disconnection and queued-value ownership.
`process::Command` executes native child processes with arguments, environment
and working-directory configuration, and reports them through `get_program`,
`get_args`, `get_envs` (sorted by name, `None` for a removal) and
`get_current_dir`. Main return values use the Termination
contract, including ExitCode and Result; process exit flushes output and runs
native exit cleanup without unwinding.

The new FusedIterator marker in core is implemented for Fuse, mutable
references to fused iterators, slice Iter/IterMut, and Vec IntoIter/Drain.
It is not yet implemented for every standard iterator or adapter.

Normal compilations load core, alloc, std, then the program. The existing
alloc prelude and macro behavior are unchanged; plain alloc paths still
require `extern crate alloc;`. Bare HIR/item-tree entry points still omit
all embedded crates from resolution. `#![no_std]` source library roots use
core's prelude and omit implicit std/alloc type and printing macro imports;
`extern crate alloc` and `extern crate std` opt into those libraries.
A no_std executable can supply `#[panic_handler]` and use `#![no_main]` to
export a native entry point. `#![no_core]` remains unsupported for user crates. Core and
alloc cannot see std or the program. Std has ordinary crate privacy. Its trusted
embedded root supplies the standard float inherent methods; user crates do not
gain primitive-implementation or intrinsic privileges from names or paths. Std
cannot define compiler lang items.

All embedded source files and macro expansions are cached together before
program files are added. The shared item tree and lazy body/signature
caches include std, so library file and item IDs stay stable across
compilations. Std is crate 2; source dependencies follow it in graph order,
then the executable crate. Without dependencies the program remains crate 3;
core and alloc retain crate IDs 0 and 1. No rustc library metadata is loaded.

`sync` reexports `Arc`/`Weak` from alloc, including supported slice ownership,
and core's bounded atomic module. `OnceLock` supports static construction,
single-winner initialization, and blocking until the value is published.
`LazyLock` supports named functions and closures
in statics, shared and mutable dereferencing, and access to an initialized value
without running its initializer.
`Mutex` and `RwLock` use acquire/release spin locks and guards that release
on destruction. Locking and exclusive access support slice and str payloads;
construction and extraction still require sized payloads. They expose lock
results and poison errors. Unwinding tests verify poison behavior.
Native contention tests use an audited C ABI bridge to call Flux-generated
lock functions from host threads.
`Vec` and `Box` have Send/Sync implementations with element bounds.

Floating math includes `mul_add`, `sqrt`, integral rounding and integer powers
for both widths. Methods that Rust exposes through std require actual std
availability, including nested imports or loaded std-using dependencies.
Nondefault floating environments are not a general supported runtime contract;
the fixed ties-even test is separate from default-environment rustc comparisons.
`env` supplies target OS/family/architecture constants and UTF-8-key variable
queries, iteration and mutation. Non-Unicode results retain their Unix bytes through VarError::NotUnicode
and the bounded owned OsString. Borrowed OsStr and Path retain arbitrary Unix bytes through genuine unsized
wrappers. PathBuf owns its bytes; comparison and hashing normalize components.
The bounded filesystem API reads bytes/UTF-8, resolves canonical paths and tests
regular-file status through native Unix calls. `rc::Rc<T>` supports
sized and slice ownership, non-atomic cloning, unique mutation and sized
clone-on-write/extraction, and remains neither Send nor Sync.

`io` provides `Read`, `Write`, `Seek`, `SeekFrom`, `BufRead` and forwarding implementations
for mutable references. Reads from byte slices and the default `read_exact`,
`read_to_end` and `read_to_string` helpers handle short reads, interrupted calls,
EOF and UTF-8 errors. File supplies advisory whole-file locks through `flock`:
`lock`, `lock_shared`, `try_lock`, `try_lock_shared` (with `fs::TryLockError`)
and `unlock`. File and Cursor supply seeking; BufReader, Take and Bytes
adapt readable streams. Write supplies partial byte writes,
`write_all`, `write_fmt` and flushing, with Vec and mutable byte-slice sinks.
Boxed writers forward to their underlying implementation. Standard input,
output and error handles have native descriptor access, locks and IsTerminal.
Output locks coordinate with print/eprint buffering. `Write` supports vectored writes.
Error kinds retain
platform categories and formatting. Stability gating for the Rust-unstable
`FilesystemLoop`, `InProgress`, `TooManyOpenFiles`, `InputOutputError` and
`Uncategorized` variant names is not implemented.

`time::Duration` reexports the canonical core type, with allocation-free Debug
formatting, normalized nanoseconds, checked and saturating arithmetic and the
`+`, `-`, `+=` and `-=` operators. Instant and SystemTime
supply monotonic and wall-clock timestamps. Native monotonic timestamps use Apple's
`CLOCK_UPTIME_RAW` or Linux's `CLOCK_MONOTONIC` through `clock_gettime`.
Native execution is tested on arm64 macOS.
