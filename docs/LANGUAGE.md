# Supported language

flux accepts a subset of Rust, edition 2024. Anything flux accepts must be
valid Rust with the same meaning, so `rustc` can check flux's behavior.
Explicit source graphs also accept a bounded edition-2018 implementation
with legacy macro, capture, iteration and temporary-scope semantics. The
[edition-2021 subset](EDITION_2021.md) has separate restrictions. File commands
default to 2024.
The command-line compiler rejects non-NFC identifier spellings in physical
source files. Semantic name paths still retain source spelling, while
procedural macro tokens normalize identifiers. The rejection prevents those
paths from selecting different bindings. String and doc-comment contents are
unaffected. Parse-only commands do not apply this semantic restriction.
This page covers syntax; later stages will narrow what is accepted further
(no `async` at first, for example) and will be documented here as they land.

## Syntax

**Items:** functions (including `const`, `unsafe`, `extern "ABI"`
qualifiers and bodiless declarations), structs (unit, tuple, record), enums
(with fields and discriminants), `impl` blocks (inherent and trait),
traits, type aliases (including generic associated types), `const` and
`static` items, inline and out-of-line modules, `use` trees, `extern crate`,
`extern` blocks (including C-variadic declarations), `macro_rules!`
definitions, macro calls in item position and among the items of traits
and `impl` blocks, and generic unions with
Copy fields (bounded as described below). `union` remains a contextual
keyword, so identifiers and macros named `union` still work. Visibilities: `pub`,
`pub(crate)`, `pub(self)`, `pub(super)`, `pub(in path)`.

**Attributes:** outer and inner attributes, with any token tree or a
`= expression` value, including edition 2024's `#[unsafe(...)]`.

**Generics:** lifetime, type and const parameters with bounds and defaults;
where clauses; higher-ranked `for<'a>` bounds; `?Sized`; parenthesized
`Fn(A) -> B` bounds; associated type arguments (`Item = T`, `Item: Bound`,
`Item<'a> = T`); `use<..>` precise capturing.
Associated type trait bounds on supertraits are implied by the subtrait.
Flux currently requires these bounds to have no lifetime arguments or
outlives predicates.

**Types:** paths (with generic arguments and qualified `<T as Trait>::X`
forms), references, raw pointers, arrays, slices, tuples, `!`, `_`, function
pointers, `impl Trait`, `dyn Trait`, and macro calls.

**Patterns:** bindings (`ref`, `mut`, `@`), wildcards, rest patterns,
literals (including negative numbers), inclusive, exclusive and half-open
ranges, paths, tuple-struct, record, tuple, slice and reference patterns,
and or-patterns.

**Expressions:** literals, paths, all unary, binary, compound-assignment,
cast and range operators with Rust's precedence; calls, method calls
(with turbofish), fields, tuple indices, indexing, `?` and `.await`; tuples,
arrays (`[x; n]` too), struct literals with `..base`; blocks (including
`unsafe`, `const`, `async` and labeled blocks); `if`, `if let` and `let`
chains, `match` with guards, `loop`, `while`, `while let`, `for`, labeled
`break`/`continue` with values, `return`; closures (`move`, `async`, typed
parameters, return types); `_` in assignments; attributes on expressions.

**Statements:** `let` with type, initializer and `else`, items, expression
statements, following Rust's rule that a block-like expression ends a
statement (`if c {} - 1` is two statements).

## Beyond syntax

Everything above parses, but only this part compiles so far; the rest is
reported as "not supported yet":

- **Items:** functions, including `const fn`; structs (named-field,
  tuple and unit structs); enums, with unit, tuple and named-field
  variants, generic ones included, and discriminants (`enum E { A = 1,
  B, C = 1 << 4, D = N + f() }`), constant expressions whose type
  `#[repr(u8)]` and the other integer types set, as `#[repr(C)]` may be
  written too (other `repr` hints are not supported yet); inherent `impl`
  blocks for them, with
  associated functions, methods (`self`, `mut self`, `&self`,
  `&mut self`, and explicit `self: Self`, `self: &Self`, `self: &mut Self`
  or `self: Box<Self>`) and constants; traits with required and provided methods
  and associated functions, associated types (`type Out: Bound;`),
  generic parameters (with defaults, `trait Add<Rhs = Self>`) and
  supertraits, and `impl` blocks of them for any type (`impl Tr for S`,
  `impl<T: Tr> Tr for W<T>`, `impl Tr for i32`, `impl Tr for &S`,
  blanket `impl<T: A> B for T`); type parameters on all of these, with
  trait bounds in their lists and `where` clauses (`fn f<T: A + B>`,
  `where T: Tr<u8>`), without defaults (`fn id<T>(x: T) -> T`,
  `struct Pair<T>`, `impl<T> Pair<T>`, `impl Pair<i32>`), structs
  included (`struct W<T: Tr>`, `where` clauses), except that a
  struct's or enum's type parameters may have defaults (`enum
  ControlFlow<B, C = ()>`), which types that leave them out get, in
  terms of the arguments before them (`ControlFlow<i32>`), as in rustc;
  nominal, trait and alias type or const parameters may have defaults, while
  function and impl parameters may not. Defaults resolve in declaration scope
  and can use earlier parameters; associated constants
  in traits, with or without a default, in their `impl` blocks and in
  generic inherent blocks (`const N: u32;`, `const N: u32 = 1;`);
  constants (`const N: i32 = 5;`); statics (`static X: T = v;`,
  `static mut X: T = v;`), of types without mutable references; type aliases (`type Pair<T> = (T,
  T);`), through which a struct's or enum's associated items, variants
  and struct expressions are named (`Alias::new()`, `Alias::A`,
  `Alias { .. }`), but not a tuple or unit struct's constructor
  (`Alias(1)`), and whose bounds are not enforced, as in rustc;
  items inside function bodies and constants' values, scoped to their
  block; modules, inline (`mod m { }`) and in
  files (`mod m;` as `m.rs` or `m/mod.rs`); `use` declarations, with
  groups, renames, globs, `self`, `super` and `crate`. Anonymous `as _` imports
  resolve and check privacy without introducing a name; trait imports still
  contribute methods to their scope and public glob reexports; and
  `unsafe extern "C"` blocks of function declarations, including
  C-variadic ones (`fn printf(format: *const i8, ...) -> i32;`), and foreign
  statics. Foreign static accesses require unsafe code; taking a raw address
  does not read the static. `link_name` selects the imported symbol and can
  use macros that expand to a string literal. Macros in an extern block
  expand to foreign declarations with that block's ABI.
  `unsafe extern "Rust"` blocks use Flux's Rust calling convention for
  externally linked functions supplied by Flux, including calls through Rust
  function pointers.
  Literal extern-block `link` attributes support the `dylib` (default),
  `static` and `framework` kinds; the link searches build scripts'
  `rustc-link-search` directories, then the macOS SDK. Other link kinds,
  modifiers, conditional options and path names are explicitly unsupported.
  Items
  may be `pub`, `pub(crate)`, `pub(super)`, `pub(self)` or
  `pub(in path)`, and flux checks privacy as rustc does. An enum's
  variants are named through it (`E::A`, `Self::A`) or imported
  (`use E::*;`, `use E::{A, B};`).
  Modules accept outer literal `#[path = "..."]` attributes, including
  selected `cfg_attr` paths. On a file module the path names the source file,
  whose directory becomes the base for its children. On an inline module
  it names the directory for its children. Paths use the declaring source
  file's directory at file scope and the active module directory inside
  inline modules. Item macro expansions use the call site's directory
  context. File modules in blocks require an explicit path unless an
  enclosing module establishes a directory there. Inner path attributes,
  duplicate path attributes and nonmodule placement are unsupported.
  Recursive loading is bounded.
- **Types:** paths (`i32`, `f32`, `f64`, `bool`, `char`, `Self`, `m::S`, `crate::m::S`,
  `Pair<i32>`, a type parameter `T`), function pointers (`fn(i32) ->
  i32`, `unsafe fn()`, `extern "C" fn(i32) -> i32`), associated types (`T::Out`,
  `Self::Out`, `<T as Tr>::Out`), `impl Trait` in functions'
  parameters and return types (below), tuples, `!`, references with or
  without lifetimes (`&T`, `&'a mut T`), raw pointers (`*const T`, `*mut T`),
  arrays (`[T; N]`, whose length is a constant expression of type
  `usize`: `[u8; 4]`, `[u8; N]`, `[u8; m::N]`, `[u8; N * 2 + 1]`,
  `[u8; double(N)]`, `[u8; Self::CAP]`, `[u8; <Concrete as Trait>::CAP]`,
  `[u8; Container::<u32>::CAP]`, or a const parameter), slices
  and `str` behind
  pointers (`&[T]`, `&mut [T]`, `&str`, `*const [u8]`),
  `core::ffi::CStr` behind a reference, and `_` for types and array lengths
  inside bodies (`let p: Pair<_> = ...`, `let bytes: [u8; _] = ...`).
- **Expressions:** literals: integer, floating point, boolean, byte (`b'a'`), `char`
  (`'a'`, `'\u{1F600}'`), string (`"..."`, `r#"..."#`), byte string
  (`b"..."`, `br"..."`) and C string (`c"..."`, `cr"..."`), with their
  escapes checked as rustc's lexer checks them; local and function names, tuples, arrays (`[a, b, c]`,
  `[x; N]` with `N` as in array types), struct expressions
  (`S { a: 1, b, ..base }`, `E::V { a: 1 }`), tuple struct and variant
  constructors (`P(1, 2)`, `E::V(1)`), unit structs and variants, field
  accesses (`s.a`, `t.0`, through references), indexing of arrays and
  slices with a `usize` (`a[i]`, `s[i]`, through references, also
  assigned to and borrowed: `a[i] = v`, `&mut a[i]`) or a range of
  `usize` (`&a[1..3]`, `&mut s[lo..]`, `a[..=n]`, `&a[..]`), and of
  types that implement `core::ops::Index` (`grid[(r, c)]`),
  paths to items in modules and associated items (`m::f`, `S::new`,
  `Self::X`, `i32::MAX`), trait items, functions and constants, through
  a type, a trait or both (`T::f`, `S::N`, `Tr::f`, `<T as Tr>::N`,
  `<T>::f`), generic arguments
  in paths and method calls
  (`id::<u8>`, `Pair::<i32>::new`, `x.m::<u8>()`), method calls,
  borrows (`&x`, `&mut x`), raw pointers to places (`&raw const x`,
  `&raw mut s.f`, which make no reference, so they may point to a
  whole `static mut` outside `unsafe`, as `core::ptr::{addr_of, addr_of_mut}`
  do), dereferences (`*r`), blocks (including `unsafe`, and inline
  constants, `const { .. }`, checked as constants are, without the
  locals around them, and which a repeat expression may repeat whatever
  their type: `[const { Cell::new(0) }; 4]`; they are evaluated where
  they are, not at compile time, so one that panics or overflows is not
  an error, where rustc reports it), `if`/`else`, `if let` and `let` chains (`if let Some(x) = a
  && x > 1 && let Ok(y) = b`), `match` with guards (`if let` guards
  too), `loop`, `while`,
  `while let`, `for` loops, labels on loops (`'a: for`, `break 'a`,
  `continue 'a`) and blocks (`'a: { ... }`, `break 'a value`), `break` (with
  a value) and `continue`,
  `return`, calls, of functions, closures and values of types bounded
  by the `Fn`-family traits (`f(x)`, `(self.f)(x)`), unary and binary
  operators, ranges (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`),
  closures (`|x| x + 1`, `move |x: i32| -> i32 { .. }`; not `async`
  ones, nor ones returning references), assignments (to locals,
  their fields and elements), `as` casts (below), `?` on `Option` and
  `Result`, and the methods `CStr::as_ptr` and, of arrays and slices,
  `len` and `is_empty`, built into the compiler.
- **Statements:** `let`, with a type, a value and `else` (`let Some(x) =
  o else { return };`), and items.
- **Patterns:** `x`, `mut x`, `ref x`, `ref mut x`, `x @ pat`, `_`,
  tuples, structs and variants (`S { a, b: x, .. }`, `E::V(x, ..)`,
  `None`), with `..` rest patterns, integer, byte, `char`, `bool` and
  string literals (`-1`, `b'a'`, `'x'`, `true`, `"add"`), byte-string
  literals on shared byte-array or byte-slice references (`b"ELF"`), constants of
  integer types, `char` and `bool` (`N`, `i32::MAX`, `Self::N`), ranges
  whose ends are either (`1..=9`, `0..N`, `5..`, `..=i8::MIN`,
  `'a'..='z'`, and `1...9` before edition 2021), or-patterns (`1 | 2`), reference patterns (`&x`), and
  array and slice patterns (`[a, b]`, `[first, .., last]`, `[x, rest @
  ..]`), with rustc's errors for lengths an array cannot have (E0527,
  E0528, E0730) and values that are neither (E0529), and exhaustiveness
  checked as rustc checks it (a slice's lengths up to the longest a
  pattern names, then the longer ones together: `&[_, _, ..]`). `rest
  @ ..` binds the elements it stands for, an array or a slice, by
  value or by reference. As in rustc, a slice pattern's elements and
  rest are places of their own (constant indices from either end and
  subslices), which the borrow checker tells apart where their indices
  differ (`[first, .., last]` of a `&mut [T]` binds both mutably), and
  an array's elements may be moved out of it one by one, what is left
  of it dropped in rustc's order; moving out of a slice is E0508.
  Structural constants composed of derived-PartialEq structs, enums, tuples and arrays
  are supported. Floating-point literal, constant and range patterns use
  numeric comparison. Signed zeros compare equal and NaNs require wildcard
  coverage. Reference constants remain unsupported,
except named shared `&str` patterns. Thin raw-pointer constants with integer
addresses support equality patterns, including inside structural aggregates.
Symbolic allocation/function addresses and wide-pointer patterns remain unsupported.
Named `&str` patterns compare string contents, including
Unicode and NUL bytes, and remain refutable. They do not make string equality
callable in constants.
- **Attributes:** outer `#[cfg(predicate)]` on ordinary items (including
  modules, imports and item macros), associated items in traits and impls,
  and declarations in extern blocks. Multiple attributes are conjunctive;
  inactive items are removed before expansion, name resolution or lowering,
  including loading out-of-line modules. Predicates share `cfg!`'s evaluator:
  `all`, `any`, `not`, `debug_assertions`, `panic = "abort"`, `unix`,
  `windows`, and the target's `target_os`, `target_family`, `target_arch`,
  `target_pointer_width`, `target_endian` and `target_vendor`. The fixed
  backend baseline recognizes `"neon"`, `"aes"`, `"sha2"`, and `"sha3"` as
  target features on Apple AArch64 and `"fxsr"`, `"sse"`, and `"sse2"` on
  x86-64. Other feature predicates are false. Flags used to build Flux do
  not change this configuration. `test`,
  features and unknown predicates are false; there are no build flags or
  test builds yet. In ordinary builds, `#[test]` removes free functions before
  collecting their names, signatures, bodies or local macros. Invalid attribute
  forms and uses outside free functions are diagnosed. This does not add a test
  harness, even when a source graph explicitly configures `cfg(test)`.
  Nested `cfg_attr` applies its selected attributes before
  semantic consumers inspect them. Block tails are selected after cfg pruning;
  explicit semicolons and remaining item statements still prevent a tail value.
  Inner file/module `cfg` and conditional
  statements, list elements and match arms are pruned before lowering.
  Macro expression fragments forwarded into lists retain this behavior.
  Record/tuple fields, enum variants, receivers, and function, closure and
  function-pointer parameters are also pruned before semantic processing.
  Removed fields and variants do not consume tuple indices or implicit
  discriminants. Expressions whose removal would leave a required operand
  missing remain unsupported.
  Also `allow`, `warn`, `deny`, `expect`, `inline`,
  `cold`, `must_use` and `doc`, which are ignored, `derive` on structs
  and enums,
  and
  `#[diagnostic::on_unimplemented(message = "...")]` on traits, whose
  message reports their unmet bounds, as in rustc.

Type checking follows rustc for this subset: the integer and floating types, `bool`,
`char`, `str`, tuples, arrays, slices, structs, enums and `!`; integer
literals default to `i32` and floating literals to `f64`; no implicit conversions; operators need
operands of the same type, except shifts, and work on integers and
`bool`, with arithmetic and comparisons also available for floating types, and comparisons for `char` and thin raw pointers
(tuples compare through `core`'s impls, as below), and on references
to them, as below. `isize` and
`usize` are 64 bits. Thin raw pointers support all six comparisons with
unsigned address ordering and compatible pointee/mutability coercions.
Wide pointers, comparisons through references to pointers, and const pointer
comparisons remain unsupported. `c"..."` is a `&'static CStr` (`core::ffi::CStr`),
and `.as_ptr()` gives the `*const c_char` (`*const i8` on both targets)
that C functions take. `core` gives `CStr` rustc's `PartialEq` (with
`CStr` and `&CStr`), `Eq`, `PartialOrd` and `Ord`, which compare its
bytes, and `count_bytes`, `is_empty`, `to_bytes`, `to_bytes_with_nul`,
`to_str`, `from_bytes_with_nul` and `from_bytes_until_nul` (with
`FromBytesWithNulError` and `FromBytesUntilNulError`) as const methods.
C string literals can initialize constants and statics.
References and raw pointers to `CStr` carry
the data address and the byte length including NUL. Their layout, optional
reference niche, and dynamic size/alignment match rustc. As in rustc, arguments after a variadic
function's `...` must be at least 32 bits wide or pointers (raw
pointers, or references to sized values): `u8`, `i16` and `bool` need a
cast to `c_int`/`c_uint` first, and a function item one to a function
pointer; `char`s pass as they are. Other types, which rustc passes as
they are (`&str`), are not supported yet.

`as` converts as rustc does: between integers, between float widths, between
integers and floats, from `bool`, `char` and
fieldless enums to integers, and from `u8` (only, E0604) to `char`; a
reference to a raw pointer to what it points to (`&mut` to `*mut` or
`*const`, `&` to `*const` only) or, for an array, to its first element;
raw pointers to each other (a pointer to a slice or `str` keeps its
length, or drops it as a thin pointer; a thin one cannot become wide,
E0607); and raw pointers to sized types to and from integers. The others
are rustc's E0606 or E0054. A reference also coerces to a raw pointer
where one is wanted (`let p: *const i32 = &x;`).

`f32` and `f64` preserve IEEE bit representations, including signed zeros and
NaN payloads in bit conversions. Runtime and constant arithmetic include
remainder. Float-to-integer casts truncate and saturate, mapping NaN to zero;
integer conversions include signed and unsigned 128-bit types. The library
provides classification and bit methods, exact decimal `FromStr`, and shortest
or explicit-precision `Debug` formatting. Floating literals keep their spelling
until inference chooses the width. Other math and format APIs remain bounded by
their implemented library methods.

A byte literal (`b'a'`) is a `u8`, a byte string (`b"ab"`) a `&'static
[u8; 2]`, which coerces to `&[u8]`, and a `char` a Unicode scalar value,
which exhaustiveness checking knows excludes the surrogates. A string
literal is a `&'static str`; `str` is unsized like `[u8]`, its UTF-8
bytes. `core` gives `u8` and `[u8]` their ASCII methods, `char` those
that need no Unicode tables (`to_digit`, `from_digit`, `from_u32`,
`len_utf8`, `is_whitespace`, the ASCII ones), and `str` `len`,
`as_bytes`, `as_ptr`, `bytes`, `chars`, `char_indices` (`Bytes` is an
`ExactSizeIterator`, and all three are iterators from both ends, with
rustc's `size_hint`s), comparisons, `str::from_utf8`, indexing by
ranges of bytes (`&s[1..4]`, which panics, as rustc's does, unless they
are within the string and at character boundaries, and `get`, which
gives `None` there) and the methods that give parts of it: `split_at`,
`trim`, `trim_start`, `trim_end`, `lines` and `split_whitespace`, with
`char::encode_utf8`. `[u8]::utf8_chunks` yields valid text with the invalid byte
sequence that follows each span. String searches accept rustc's patterns: a
`&str` (an empty one matching at every character boundary), a `char`, a
`[char; N]`, `&[char; N]` or `&[char]` (any of its characters), or a
closure or function `FnMut(char) -> bool` (the characters it is `true`
for): `starts_with`, `ends_with`, `contains`, `find`, `rfind`,
`strip_prefix`, `strip_suffix`, `split_once`, `rsplit_once`,
`trim_start_matches`, `trim_end_matches`, `split`, `rsplit`,
`split_terminator`, `split_inclusive`, `splitn`, `rsplitn`, `matches`,
`rmatches`, `match_indices` and `rmatch_indices`, whose matches and
parts are rustc's, overlapping `&str` matches included; as in rustc,
`trim_matches` and the iterators' back ends take only the patterns of
single characters (not a `&str`).
`char::is_alphabetic`, `is_alphanumeric`, `is_lowercase` and `is_uppercase`
use complete generated Unicode property tables. `char::UNICODE_VERSION` is available through the char module.
The generation check uses the selected Rust toolchain; native comparisons cover
every Unicode scalar. `str::to_lowercase` uses complete Unicode 17 lowercase
mappings and contextual final sigma; ASCII conversion preserves non-ASCII UTF-8.
`char::to_lowercase` and `to_uppercase` return cloneable, double-ended,
exact-size iterators over context-free Unicode mappings. One scalar can expand
to several; char casing does not apply whole-string final sigma. The mapping
generator checks all Unicode scalars against pinned Rust Unicode 17 data.
Other Unicode case conversion APIs remain unsupported. Programs print with `println!` and the other
printing macros (below), or through C.

Discard assignments (`_ = expression`) evaluate the right-hand side without
moving a named place. Values created on the right are dropped at the end of
the assignment. General tuple/struct destructuring assignment remains outside
the subset. Record-pattern fields may use `cfg` and `cfg_attr`; disabled fields
are removed before binding and duplicate-field checks.

`extern crate self as alias` names the current crate, including inside nested
modules. `extern crate dependency as _` loads a dependency and honors
`macro_use` without creating a lexical or extern-prelude name. Missing crates
still report an error. Documentation comments become `doc` attributes before both declarative
and procedural macro matching. Format macros, `panic!` and `unreachable!` can obtain their format string
from nested macros such as `concat!` and `stringify!`, also through a
forwarded `expr` fragment; remaining argument expressions retain ordinary
expansion and evaluation.

Values of `Copy` types are copied: integers, `bool`, raw pointers,
shared references, tuples and arrays of `Copy` types, structs that
implement `Copy` and type parameters bounded by it. Other values are moved, and
flux reports uses after a move, including partial moves of fields, as
rustc's borrow checker does. `#[derive(Clone, Copy, PartialEq, Eq,
PartialOrd, Ord, Default, Debug, Hash)]` implements those traits for a struct
as rustc does (for a generic one, where its parameters implement them;
one with lifetime parameters, for every lifetime),
comparing fields in order for `PartialOrd` and `Ord`, and making each
field's default for `Default`, and hashing an enum's discriminant (of
its `repr` type, `isize` by default, if it has more than one variant)
then each field for `Hash`. `Debug` writes what rustc's expansion writes
(`Point { x: 1, y: 2 }`, `Pair(1, "a")`, `Unit`, and `{:#?}` over several
lines), and a field that does not implement it is "`T` doesn't implement
`Debug`", at the field.

A tuple pattern resolves its constructor in the value namespace. A record
pattern uses the type namespace, so a same-named type and tuple variant can
coexist as Rust permits.

Macro calls are expanded where they are written: in items, statements,
expressions, patterns and types. `macro_rules!` macros work as in rustc:
rules tried in order, matched as rustc's macro parser matches them
(fragments `expr`, `ident`, `ty`, `pat`, `pat_param`, `tt`, `literal`,
`block`, `stmt`, `path`, `lifetime`, `vis`, `item` and `meta`,
repetitions `$(..)*`, `+` and `?` with separators, nested), with rustc's
errors ("no rules expected `x`", "unexpected end of macro invocation",
local ambiguity, a fragment followed by what its kind does not allow,
"recursion limit reached while expanding `m!`" past the crate recursion limit
(default 128, configurable with `#![recursion_limit = "..."]`)). The `type_length_limit`
attribute accepts a non-negative integer string and has no effect, as on stable rustc. Empty statement
expansions do not hide the preceding tail expression. Items and semicolons
still prevent it from becoming the block's value. Forwarded type fragments
remain grouped in casts such as `value as $t << count`; their synthetic
grouping does not appear in `stringify!` output. A macro is in scope after its definition, to the end of
its module or block (and after the module, with `#[macro_use]`), and
everywhere as `crate::m!` with `#[macro_export]`; `use m;` makes it
nameable by path (`crate::a::m!`, `self::m!`), as rustc's 2018 idiom
`pub(crate) use m;` does. In source dependency graphs, exported macros may
be renamed or reexported transitively; `$crate` retains the defining crate's
identity, including when captured tokens are forwarded or a macro generates
another macro. It does not bypass privacy and is distinct from the literal
`crate` token or an `ident` fragment. Item collection remains sequential;
macro lookup requiring later imports or a general expansion fixed point may
be rejected. Body macros can generate block-scoped `use` items, including
inside nested expansions; other generated local item kinds remain unsupported.
If later imports change a body macro's selected definition after collection,
Flux rejects the call instead of reusing its earlier expansion.
Hygiene is rustc's mixed-site hygiene: a local variable or label
a macro's definition writes is not the caller's, and the reverse,
except that a macro defined in a function sees the locals in scope at
its definition. Items a macro defines are found by name, from anywhere.
`core` has rustc's `assert!`, `assert_eq!`, `assert_ne!`,
`debug_assert!`, `debug_assert_eq!` and `debug_assert_ne!` (on without
`-O` and off with it, as in rustc; `-C debug-assertions[=yes|no]`
overrides that), `panic!`, `unreachable!`,
`todo!`, `unimplemented!`, `matches!`, `format_args!`, `write!`,
`writeln!`, `concat!`, `stringify!`, `line!`, `column!`, `file!`,
`module_path!`, `cfg!` (`debug_assertions`, `panic`, the target's
`target_os` and the like), `cfg_select!` and `compile_error!`, and `std`'s `print!`,
`println!`, `eprint!`, `eprintln!` and `dbg!`, which programs see as
rustc's see them in `std`'s prelude, by name or as `std::println!`
(not `core::println!`). Format strings are read and checked as rustc
reads them: positional, named and captured arguments, `{{` and `}}`,
fill, alignment, sign, `#`, `0`, width and precision (written, `1$`,
`name$` or `.*`), and the traits `Display`, `Debug` (with `x?` and
`X?`), `LowerHex`, `UpperHex`, `Octal`, `Binary`, `LowerExp`,
`UpperExp` and `Pointer`, each argument implementing its
placeholders', with rustc's errors where rustc reports them. Output is
byte for byte rustc's. stdout is line-buffered as std's is (what is
left without a newline is written when `main` returns, and lost if the
program panics); stderr is not. A panic prints std's message to stderr
(`thread 'main' (id) panicked at file:line:column:`, the message, and
the note about `RUST_BACKTRACE`) and aborts; the location is where
rustc's is, through `#[track_caller]` functions (`unwrap`, `expect`,
indexing, `clamp`, and the program's own), with the file named as it
was given to the compiler, except that code a `macro_rules!` macro
defines reports where it is written rather than the macro's call.
Constant evaluation reports a literal message, and `panic!("{}", s)`
of a `&str`, as rustc does. `let args = format_args!(..);` (rustc
keeps the arguments alive for the `let`), `format!` and `vec!` are supported. Source inclusion and generated body
items follow the bounds below.

`include!`, `include_str!` and `include_bytes!` resolve filenames relative to
physical source files, including dependency modules and macro expansions.
`concat!` and `env!` can supply eager filenames, including generated files
under `OUT_DIR`. Included syntax retains physical source locations. Items
produced in impls and function blocks enter the ordinary item scopes. Virtual
source inclusion and calls first discovered after body-item collection remain
explicitly unsupported. This loads supplied generated output; Flux does not
run build scripts or resolve packages internally. The `flux build --cargo` adapter
uses Cargo/rustc for host preparation and passes supplied source-graph inputs.
`SourceDb::set_crate_env` provides isolated per-crate `env!`/`option_env!` values,
including separate OUT_DIR paths; an explicit empty environment hides process
values. Standalone compilations without that input retain process lookup.
Package builds also read the caller's variables through `SourceDb::inherit_env`,
except names that Cargo sets itself.

Values are dropped as in rustc: a binding at the end of its block, in
reverse order of declaration, then the function's parameters; a
temporary at the end of its statement (a block's tail expression's
before the block's bindings, as edition 2024 does), or at the end of the
block when a `let` borrows it (`let r = &make();`); a value about to be
overwritten by an assignment. Dropping a value runs its type's `Drop`
impl, if it has one, then drops its fields in order. A value moved out
is not dropped, one moved out on some paths only is dropped where it
was not, and a struct with some fields moved out drops the rest. As in
rustc, `drop` may not be called directly (E0040), fields may not be
moved out of a struct with a `Drop` impl (E0509), a `Drop` impl must be
for a struct, with distinct type and lifetime parameters as its
arguments (E0120, E0366), and only the bounds, on types and lifetimes,
that the struct has or implies (E0367),
`Copy` is not for types with destructors (E0184), constants and
`const fn`s may not drop values whose `drop` runs code (E0493), and a
temporary may not be dropped while borrowed (E0716).
Structs, enums, tuples, arrays and slices cannot be passed to C yet.

An array's length is part of its type: `[i32; 3]` and `[i32; 2]` differ
("expected an array with a size of 3, found one with a size of 2").
Concrete associated constants, including trait-qualified paths and constants of
concrete generic impls, use the same evaluator as arithmetic, blocks and const
function calls. These are stable Rust const expressions, not generic const
expressions such as `[u8; N + 1]` or `[u8; T::CAP]`.
A length written as a constant is evaluated while types are checked,
by the same evaluator as other constants, so its errors (E0080, a
cycle) stop type checking, as in rustc. A repeat expression's value
must be `Copy` unless the length is 0 or 1 or the value is a constant
(E0277), and its length may not name a local (E0435). A length other
than a literal or a path is an anonymous constant, as in rustc: it may
not use generic parameters ("generic parameters may not be used in
const operations"; a repeat count that names a type parameter is
"constant expression depends on a generic parameter"), nor `Self`
where it is generic. A slice (`[T]`)
has no size of its own, so it exists only behind a pointer: a value,
binding, parameter or field of a slice type is E0277, as in rustc
(unsized struct fields are not supported yet). A reference to an array
becomes a reference to a slice where one is expected (`let s: &[i32]
= &a;`, `f(&mut a)`), as rustc's unsizing coercion does, and a
reference to a reference, or to a type that implements
`core::ops::Deref`, becomes the reference expected (`f(&&x)` for `f(x:
&T)`, `f(&w)` for a `w: Wrapper<T>`), as rustc's deref coercion does. An index must
be a `usize` or a range of them (E0277, "the type `[i32]` cannot be
indexed by `i32`"); indexing a type that does not implement
`core::ops::Index` is E0608. Other indexing than an array's or slice's
by a `usize` is `*Index::index(&a, i)`, or `*IndexMut::index_mut(&mut
a, i)` where the place is assigned to or borrowed mutably (E0594 and
E0596 without `IndexMut`), found on each type the base dereferences to
and then, for an array, on the slice it unsizes to, as in rustc; the
base is borrowed before the index is evaluated, without a two-phase
borrow, so `&mut s[..s.len() - 1]` is E0502 as in rustc. `core`
implements both for `[T]` with each range type, which panic as rustc's
do, with rustc's messages, and the program may implement them.
Indexing is checked at run time: an index past the end panics, and
one known at compile time to be past an array's end is rustc's
deny-by-default `unconditional_panic` ("this operation will panic at
runtime"), or E0080 in a constant. As in rustc, borrowing an element
borrows the array, whatever the index: `&mut a[0]` and `&mut a[1]`
conflict (E0499), and elements may not be moved out of (E0508).
`len` and `is_empty` are built into the compiler, as is the length of
an array. `core::array` implements, with const generics as rustc's
`core` does, `Copy`, `Clone` (a copy for `Copy` elements, as rustc's
specialization makes it, else each element's `clone` in turn),
`PartialEq` (`==` and `!=` on arrays of one length, and with slices
and references to them either way round: `s == [1, 2]`, `w == b"fn"`),
`Eq`, `PartialOrd`, `Ord` (`<` and the others, as slices compare) and
`Debug` of arrays whose elements implement them, `Default` of arrays
of up to 32 elements (any element type for none), and `IntoIterator`
for `[T; N]`, `&[T; N]` and `&mut [T; N]`; and `array::from_fn` and
arrays' `map`, `as_slice`, `as_mut_slice` and `each_ref` (`each_mut`
is not supported yet). `core::slice` gives slices `first`, `last` and
`get` (`Option<&T>` for an index, `Option<&[T]>` for any range of
them, through rustc's `SliceIndex`),
`iter` and `iter_mut`, iterators over references from both ends
(`Iter<'a, T>`, `IterMut<'a, T>`), and `IntoIterator` for `&[T]` and
`&mut [T]`, so `for x in slice` works, and `for x in &array` and `for
x in &mut array` iterate a slice of the array. `for x in array` and
`array.into_iter()` iterate it by value, with `core::array::IntoIter<T,
N>` (with `as_slice`), which moves the elements out one by one and
drops those it has not given when it is dropped. `TryFrom<&[T]> for [T; N]`
copies `Copy` elements when the slice length is exactly `N`, otherwise returning
`core::array::TryFromSliceError`. `core::slice` also
has `first_mut`, `last_mut`, `get_mut`, `split_first`, `split_last`,
`split_first_chunk::<N>` (a borrowed array prefix and remaining slice, or `None`
when too short; zero gives an empty prefix and the complete suffix),
`split_last_chunk::<N>` (the remaining slice and a borrowed array suffix;
zero gives the complete prefix and an empty suffix),
`swap`, `reverse`, `rotate_left`, `rotate_right`, `split_at`,
`split_at_mut`, `copy_from_slice`, `clone_from_slice`, `fill`,
`contains`, `starts_with`, `ends_with`, `windows`, `array_windows::<N>`, `chunks`,
`chunks_exact`, `chunks_mut`, `chunks_exact_mut` (with
`into_remainder`), `rchunks`, `rchunks_exact` (iterators from both
ends), `copy_within` (with any range, `core::ops::RangeBounds`), `binary_search`
(`_by`, `_by_key`, rustc's algorithm, so it finds the same one of equal
elements), `is_sorted`, and the `sort_unstable` forms, an in-place
quicksort that sorts up to 20 elements by insertion as rustc does (and up to
32 of a `Copy` type by merges, inside longer slices), and
may order equal elements differently beyond. `sort`, `sort_by` and
`sort_by_key` are in `alloc`: a stable merge sort through a buffer. Slices are
`PartialEq`, `Eq`, `PartialOrd` and `Ord`, comparing elements in turn
(`a[..2] == b[..2]`, `s < t`). The slice and array iterators are `ExactSizeIterator`s (see
`core::iter` below). Slices'' methods are found on arrays, and references to them,
as rustc's method probe finds them: the array is borrowed and the
reference unsized to a slice's (`arr.iter()`, `(&mut arr).last()`). Other
methods of arrays and slices, and arrays in `const
fn`s through references are not supported yet; neither is slicing in
constants, which rustc's `core` allows only unstably (E0658).

Generic items are checked once, in terms of their parameters, and
compiled once per set of arguments the program uses them with
(monomorphization). A type parameter has the methods and operators of
the traits its bounds name, and no fields; it is moved, never copied.
An associated type is what the `impl` block for its types says, or what
a bound says (`T: Tr<Out = i32>`, also inside a bound on an associated
type: `type N: Add<Output = i32>;`); otherwise, for a type parameter, it
is a type of its own, as in rustc. Its trait must hold wherever it is
named: `<T as Tr>::Out` needs `T: Tr` (E0277) in signatures, bounds,
`impl` headers, annotations and paths, reported where rustc reports it.
Blocks for different instances of a struct (`impl Pair<i32>` and
`impl Pair<u8>`) may define the same name, and the type a method is
called on picks one.

Trait method signature checking uses the impl header's bounds to infer
parameters determined by associated outputs, such as `R` in
`impl<F, A, R> Adapter<A> for F where F: FnMut(A) -> R`.
Every selected impl's requirements must hold independently. A caller bound
without an output equality keeps that output abstract. This also handles
chains of output equalities in signature checking and MIR candidate discovery.
A shared rigid solver context retains original caller memberships separately
from normalized output keys. Finding a candidate does not prove its bounds;
MIR still checks the selected impl's lifetime and associated-output requirements.
An output-only impl parameter may bind to an abstract caller projection when
its owner membership is independently available. Header matching binds earlier
structural inputs before checking dependent arguments such as `Flat<F, F::Output>`.
Inherited `Self::Output` stays abstract when only a conditional impl supplies it;
unconditional definitions and explicit trait-object equalities remain usable.


Const parameters (`struct Stack<T, const N: usize>`, `impl<T, const N:
usize> Stack<T, N>`, `fn sum<const N: usize>(a: [i32; N])`, `trait
Pick<const I: usize>`) are stable Rust's `min_const_generics`: of an
integer type, `bool` or `char` (other types are rustc's "`f32` is
forbidden as the type of a const generic parameter", and one naming
another parameter E0770). Type aliases to permitted primitive types are resolved
in the parameter's declaration module, preserving privacy and argument checks.
A parameter is a value of its type in
expressions (`N`), an array's length (`[T; N]`, `[x; N]`) and an
argument of other items (`Stack<T, N>`, `sum::<N>`), but not part of a
constant expression: `[T; N + 1]` is "generic parameters may not be
used in const operations", as `generic_const_exprs` is unstable, and a
pattern may not name one (E0158). Arguments are literals (`3`, `true`,
`'a'`), constants and parameters (`Stack<i32, LIMIT>`), blocks of
constant expressions (`{ N * 2 }`, `{ -1 }`), each an anonymous
constant of the parameter's type, `_`, or inferred (`sum([1, 2, 3])`
has `N = 3`; one that cannot be is E0284). A path argument is a type
if it names one, else a constant, as in rustc, and one of the wrong
kind is E0747; wrong counts are E0107, and arrays or instances of
different values are E0308 (`expected an array with a size of 3, found
one with a size of 4`, `expected `Stack<i32, 3>`, found `Stack<i32,
4>``). Each instance is monomorphized per value, as rustc does. Nominal, trait
and alias const defaults use the parameter's declared type and can depend on
earlier const parameters. Explicit partial expression arguments use trailing
defaults; bare constructors retain ordinary expected-type inference. Generic
arithmetic in defaults remains subject to stable `min_const_generics` rules.

A struct's bounds must hold wherever it is named, and are not assumed
there, as in rustc: `fn f<T>(w: W<T>)` with `struct W<T: Tr>` needs
`T: Tr` too (E0277, or E0271 for `Tr<Out = i32>`), and so do `impl`
blocks for it, annotations and paths in bodies, and the values its
constructor and struct expressions are given. Its fields may name its
bounds' associated types (`made: S::Out`). `#[derive]` keeps its bounds.

An associated constant of a trait is the `impl` block's for the type it
is named on, or the trait's default, which may use the block's other
constants (`const DOUBLE: u32 = Self::SIDES * 2;`), and whose type
may be one of its associated types (`const N: Self::Repr;`). Like one of
a generic block, it has a value per type. As in rustc, one that code
without generic parameters names is evaluated, and its errors (such as
overflow) reported, whether that code is used or not; one that generic
code names is evaluated for the instances `main` reaches, so its errors
are reported only by `fluxc build`, as rustc reports them only in a full
build.

`core::ops::Deref` and `DerefMut` make a type dereference as a
reference does: `*w` is `*Deref::deref(&w)`, or `*DerefMut::deref_mut(&mut
w)` where it is assigned to, borrowed mutably, or the receiver of a
`&mut self` method, as rustc decides, and fields, methods and indexing
look through it (`w.x`, `w.len()`, `w[0]` for a `Deref<Target = [T]>`),
also several levels deep and mixed with references. As in rustc,
writing through a type without `DerefMut` is E0594 or E0596 ("cannot
assign to data in dereference of `W`"), moving out of one is E0507
("cannot move out of dereference of `W`", or "of index of `I`" for
`Index`), and a type that does not dereference is E0614.
Field and index autoderef stop after 128 steps with a recursion-limit
diagnostic if dereferencing continues, including cyclic `Deref` targets.

Methods are found as rustc finds them: on the receiver's type, then on
each type it dereferences to, the type's own methods before those of
traits, and those of traits only if the trait is in scope (defined or
imported in the module, or in the prelude) or bounds a type parameter.
A by-value method on `&T` competes with a method borrowing `T` at the same
actual receiver type; inherent methods and methods from a type parameter's
bounds retain their priority. Repeated by-value trait calls on concrete
`&mut T` receivers can still reject as moved, and competing dynamic-object
methods can still report ambiguity.
A call of a generic function or method must meet its bounds, and an
`impl` block must define its trait's required methods with its
signatures; flux reports what rustc does where they do not (E0277,
E0599, E0046, E0053, ...), and conflicting `impl` blocks of a trait.
Callable impls with incompatible late-bound lifetime binders emit the
`coherence_leak_check` lint when their erased headers intersect. Actual
overlaps remain errors.
In a trait impl, unqualified `Self::Out` can name an associated type of a
supertrait. Lookup substitutes generic arguments through every edge and
rejects ambiguous declarations or distinct instantiations. Represented function
signatures map selected-impl lifetime parameters through Self's header slots;
references returned by an iterator can therefore outlive its receiver borrow.
Record expressions can use `Self::Out { ... }` or `T::Out { ... }` when
the projection resolves to a struct or union without region slots.
Callable method bounds use the same selected associated-item rows as their
function signatures. Generic Fn/FnMut/FnOnce calls check these input rows;
captured callbacks carry the requirements through their closure contracts.
Inherited projections with unrepresented trait-argument rows, inherited types
outside function signatures, and selected impls requiring additional slot
substitutions remain unsupported. Reference-bearing inherited projections in
function-pointer binders also reject, including through aliases, generic
wrappers and defaults.
Carrier detection is conservative when fields or projections can hide a binder;
scalar inherited callback signatures remain available.
These lookup candidates do not become assumptions when checking the impl.

Bound methods on associated types, opaque types and generic aggregates require
the providing trait to be in scope. Direct type parameters expose their bound
methods without imports, as do trait objects for their principal and supertraits.
The enclosing trait impl brings its trait into scope inside its methods;
unrelated bounds do not make conflicting methods visible.

Calls of trait methods are static: each calls the method of the
`impl` block for its types, chosen when the program is compiled.
Operators on other types than integers and `bool` call the methods of
`core::ops`'s traits (`Add`, `AddAssign`, `Neg`, ...) and
`core::cmp::PartialEq` (`==`, `!=`) and `core::cmp::PartialOrd` (`<`,
`<=`, `>`, `>=`), which `core` implements for the integers and `bool`
too, so generic code can use them; `&a == &b` and `&a < &b` compare `a`
and `b`.

Generic associated types keep their own lifetime, type and const arguments
separate from their trait's arguments. A selected impl substitutes its header
parameters before the family's parameters. Declaration and impl bounds, required
`Self: 'a`, `T: 'a` and `'b: 'a` bounds, output lifetime bounds and represented
associated output equalities are checked. Lending methods can return shared or
mutable references; the borrow checker preserves independent owner-data and
receiver lifetimes through iterator items and nested associated families.
Family-local type parameters retain their implicit `Sized` bound unless declared
`?Sized`.

Associated equality bindings can supply family-local type and const arguments,
such as `ArraySize<ArrayType<T> = [T; N]>`. Owner arguments and family arguments
remain separate during selection and substitution. Lifetime-bearing equality
arguments remain explicitly unsupported.

MIR uses declared static bounds on associated outputs, including static bounds
inherited through their output traits. Type/const-only family projections can
outlive a region when their owner and every family type argument do. This proof
requires region-free inputs; lifetime-bearing projection occurrences retain their
separate region-table checks.

Associated-output declaration bounds and inherited bounds use the captured inputs
of the same owning trait occurrence. Impl-associated definitions are substitutions
for signature and supertrait comparisons. Type-only equalities implied by original
header bounds are available during these proofs; required equalities remain
obligations. Selected impl prerequisites are checked before their associated values
are used. Family-local where-equality proofs still require separate output-region
mapping and retain an explicit unsupported diagnostic in this declaration path.

Trait objects reject callable GATs. A family unavailable because of a `Self: Sized`
bound, including one implied by a supertrait, is excluded from object requirements.
An ordinary associated projection can appear in an object argument when its
selection inputs have region rows. Outlives checks use those rows to prove the
associated output's bound.
Associated-family region inputs in function-pointer signatures remain explicitly
unsupported. A generic outlives clause can repeat the declared output bound on
the same associated projection occurrence. Additional lifetime-bearing
projection bounds remain unsupported.
An open correctness case remains when a family projection normalizes without a
satisfying higher-ranked callable impl: a static-only callback bound can be
admitted where Rust requires a universally callable input. The isolated evidence
is recorded in `out/family-static-callback-review`; this shape is not claimed
verified by the family support tests.
Associated type defaults, inherent associated types, `?Sized` outputs
and arguments on the left side of associated-type bindings remain unsupported.
Lifetime-bearing trait admission remains bounded to represented signatures; this
does not admit every combination of trait parameters, supertrait regions and
dynamic or opaque outputs.
Represented inherited trait lifetimes and method-local associated-type bounds
retain their original region rows. Method-local memberships keep their outputs
abstract when comparing an implementation with its trait declaration.
Lifetime-only methodless marker traits may carry borrowed type arguments through
supertraits with region-free declarations and no associated items. Admission
reconstructs the supertrait types and region rows; it does not bypass impl or
caller lifetime obligations.

`Sized` is, as a bound and implicitly: every type
is sized but slices, `str` and trait objects, and a type parameter is
`Sized` unless bounded `?Sized` (`fn f<T: ?Sized>(x: &T)`, `impl<T:
?Sized + Tr> Tr for &T`), as in rustc; a trait's `Self` is not, so its
provided methods must say `where Self: Sized` to take or hold `Self` by
value. A value, parameter or struct argument whose size is unknown is
E0277, and so is a call or `impl` block that needs a parameter to be
`Sized` with an unsized type. A struct's last field may not be of an
unsized parameter's type yet (unsized structs are not supported), and
`?Sized` on return-position `impl Trait` remains unsupported. Associated types
and anonymous argument parameters may relax Sized.

Trait objects (`dyn Tr`, `dyn Tr<i32>`, `dyn Iterator<Item = u32>`,
`dyn Fn(i32) -> i32`) exist behind references and raw pointers (`&dyn
Tr`, `&mut dyn Tr`, `*const dyn Tr`), each a pointer to the value and
one to its type's vtable. A reference or pointer to a value of a sized
type that implements the trait becomes one to a trait object at every
coercion site and in casts (`&x as &dyn Tr`), and one to a trait object
becomes one to a supertrait's (upcasting); the type must implement the
trait with the associated types the object gives (E0277, E0271) and be
sized. A trait object implements its trait and supertraits, so their
methods are found on it, provided ones included, and called through
its vtable; `dyn Fn`-family objects are called like functions. Its
trait must be dyn compatible, as rustc's rules say (E0038: no `Self:
Sized` supertrait, no `Self` as a supertrait's parameter, no
associated constants, and each method without `where Self: Sized`
takes `&self` or `&mut self` (or `self`, which cannot be called on a
trait object, E0161), has no type parameters, and names `Self` only in
its receiver or as `Self::Item`); every associated type must be given
(E0191) and every parameter whose default names `Self` (E0393); other
non-auto traits beyond the principal are rejected. Represented auto-trait
bounds, including Send and Sync, can accompany it; coercion proves required
markers and may erase them. A bare
trait as a type (`Tr`, `Tr + Send`) is E0782 from edition 2021; editions
2015 and 2018 read it as a trait object. A method with `where Self: Sized` "cannot be
invoked on a trait object". A trait object's lifetime bound (`dyn Tr +
'a`) is, unless written, rustc's default: the reference it is behind,
`'static` elsewhere. What a value made a trait object holds must
outlive it, a bound may only shorten (behind `&mut` too, as rustc's
unsizing coercion allows), and a parameter's lifetime bound (`T:
'static`) holds of a trait object if its bound does (E0310, E0521, as
rustc reports them). Shared trait-object references in constants and statics
retain concrete values, vtables and reachable methods, including indexed views
into named constant slices. Their original allocation and byte offset are retained.
Raw trait-object constants can hold null or one-past data pointers without reading
the pointee; references retain alignment, bounds and validity checks. Normal
`Sync` and constant validity checks still apply. Boxed trait-object constant evaluation remains
unsupported. Structs may end in a trait object, including nested generic tails.
Structural unsizing preserves prefix fields through references, raw pointers,
Box, Arc, Rc, Pin and NonNull. Dynamic layout and destruction include every
prefix before the terminal object. Non-callable objects retain lifetime rows inside principal type
arguments and associated equalities, including borrowed iterator items. Those
arguments are invariant independently of the object lifetime bound. Explicit
trait lifetime arguments use their occurrence rows. A quantified principal such
as `dyn for<'a> MakeWriter<'a, Writer = Box<dyn Write + 'a>>` retains a
separate binder and its equality rows. Calls instantiate those rows; conversions
prove the implementation and equalities for every bound lifetime. Each binder
must occur in the principal's lifetime arguments, and every principal lifetime
argument must name a bound lifetime. Free captures may occur in type/equality
arguments. Projected recipes, binders introduced only in type/equality arguments,
and unrepresented supertrait argument
transforms remain restricted. Ordinary unquantified nested objects and
region-bearing function-pointer arguments retain their existing restrictions. Same-object
reference-to-raw-pointer casts preserve metadata; checked Any downcasts are
supported with represented auto-trait bounds.
Callable objects retain a relative input/output region recipe when their inputs
contain nested references or captured lifetimes. Bound input lifetimes stay
separate from captures, including static aliases and repeated borrowed tuple
inputs. Direct calls preserve borrowed output links to those inputs and captures.
Function-item conversions check those output links against the object signature.
Generic `Fn` bounds retain those output links when forwarding a callable object.
Owned nested object inputs such as `Box<dyn Any + Send>` are represented.
A trait's crate may
write inherent `impl dyn Tr` blocks (E0116 elsewhere), whose methods
trait objects of it have.

Struct- and enum-level `#[non_exhaustive]` retains its defining crate through
aliases and reexports. Outside that crate, struct construction/update is
rejected, tuple/unit constructors are private, struct patterns require `..`,
and enum matches need a wildcard. Same-crate use remains exhaustive.
Variant-level attributes preserve the same crate boundary. External tuple/unit
value constructors are private, including unit and tuple patterns. Their type
namespace stays public for imports, reexports and record-style patterns.
External record construction is rejected, and record-style patterns require
`..`. A variant attribute alone does not make its containing enum open.

A pattern that is not a binding sees through references, and then binds
by reference, as rustc's default binding modes do: `Some(x)` matching a
`&Option<i32>` binds `x: &i32`. Edition 2024's rules hold: `mut`, `ref`
and `&` may not be written where a pattern already borrows. `match`es
must be exhaustive (E0004) and `let` and parameter patterns irrefutable
(E0005), checked as rustc checks them, integer ranges included, and
reported with the patterns rustc gives for what is not covered
(`E::B(_)`, `6_u8..=u8::MAX`, `usize::MAX..`). Where patterns name
constants, those checks wait for the constants' values, so they come
with constant evaluation's errors, after type checking, but report
the same. Values are moved into
bindings once an arm's pattern and guard match; a guard sees the values
it would move by reference, and may not move them, change the value
matched (E0510) or write through `ref mut` bindings (E0594), as in
rustc; a guard that fails tries the next alternative of an or-pattern. A `match` tests what its arms look at, in
order, so moving out of one variant's field and using the enum again is
a use of a partially moved value, as in rustc; drops of enums with
moved-out fields drop what the variant they hold still has.
`#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]` works on
enums as on structs; `PartialOrd` and `Ord` order variants by their
discriminants, then the fields of the same variant, as rustc's do.
`#[derive(Default)]` on an enum makes the unit variant marked
`#[default]`, without bounds on its parameters, with rustc's errors for
none, several, one with fields or with a value, and `#[default]`
without the derive.

Operators work on references to integers and `bool` as in rustc,
which match ergonomics makes common (`match &p { (a, b) => a + b }`):
`&a + b`, `a + &b`, `&a + &b`, `a += &b`, `-&a` and `!&a` call
`core`'s impls of the operator traits for references, which give the
value's type; a shift takes any integer type on its right, by value or
by reference; `==` and `!=` compare what references point to (`&mut`
ones too), through `core`'s `impl PartialEq<&B> for &A`, and `<`, `<=`,
`>` and `>=` through `impl PartialOrd<&B> for &A` (and the one for two
`&mut`s), so generic code bounded by these traits takes references. As
in rustc, `<` wants the same kind of reference on both sides (E0308),
where `==` takes either, and `m < m` of a `&mut` borrows it mutably
(E0502). Where the operands are,
past one reference each, integers of different types, the error is
rustc's pair (`&i32 + u8` is E0277 and E0308), and the other unmet
combinations are E0277, E0369, E0368 and E0600 as in rustc. In
constants and `const fn`s, an operator that calls a trait's method is
an error, as rustc's are not stably `const`: E0658 for `core`'s impls,
E0015 for the program's.

`x?` is the value in `Some(x)` or `Ok(x)`; on `None` or `Err(e)`, the
function returns `None`, or `Err(From::from(e))`, dropping its locals
as `return` does. As in rustc, the function must return an `Option` for
an `Option` and a `Result` for a `Result`, whose error type converts
from `e`'s with `core::convert::From` (each type from itself, the
program's impls, and the integer conversions that lose nothing), and
the errors are rustc's E0277 messages for the `Try` and `FromResidual`
bounds its desugaring has, E0308 where the value has another type than
wanted, and E0572 and E0658 in constants and `const fn`s. `?` moves its
operand, as rustc's `Try::branch(x)` does. On a `core::ops::ControlFlow<B,
C>`, `x?` is the `Continue` value, and returns the `Break` from a
function that returns a `ControlFlow<B, _>`, with rustc's errors for
the other combinations. `?` is built into the compiler for these three
types; `core` also has rustc's `Try` and `FromResidual` traits for them,
which `try_fold` and its relatives are bounded by, but which programs
cannot name, as they are unstable in rustc (`Poll`, the other type
rustc implements them for, is not supported).

Constants are evaluated at compile time, calls to `const fn`s included,
and overflow, division by zero or a panic (`None.unwrap()`) there is
an error, as in rustc. So are enums' discriminants, whether the enum is
used or not, with rustc's checks: a discriminant counted past its
type's maximum (E0370), a value assigned twice (E0081), and one that
needs itself (E0391). As in rustc, `E::A as i32` needs only `A`'s
discriminant, so `B = Self::A as isize + 1` works, but making a value
of the enum or matching on it, even in a `const fn` it calls, needs
them all. So is
arithmetic in ordinary code that rustc can tell overflows, such as
`let x: u8 = 255; x + 1` (its deny-by-default `arithmetic_overflow`
lint), even with overflow checks off. Scoped lint attributes control
`arithmetic_overflow` and `unconditional_panic`. The corresponding runtime
checks and constant-evaluation errors still apply when these lints are allowed.

Items declared in a block are visible throughout it, before their
declaration too, and in the blocks inside it, where they shadow outer
items of their names, as in rustc: the block is an anonymous module
whose names are looked up in the module around it. `self` and `super`
name that module, and a private item in a block is private to it. An
inner function sees none of its outer function's locals (E0434),
generic parameters or `Self` (E0401), and an inner constant no local
(E0435).

A path to a function (`double`, `S::new`, `<S as Tr>::m`, `id::<u8>`)
not called is a value of the function's own item type, written by
rustc as `fn(i32) -> i32 {double}`, which holds nothing; it coerces to
a function pointer of its signature where one is wanted (an annotation,
an argument, a field, a return value, an `as` cast), and `if` or
`match` arms or array elements naming different functions (or
closures that capture nothing) coerce to one, as in rustc.
When a join infers the type arguments of free function items, Flux can
retain their fixed regions alongside the signature's per-call regions.
The items must have matching region layouts, and their bounds are checked
when the pointer is formed. Closure captures retain the pointer's regions.
A function pointer parameter can borrow a callable trait object with
independently elided input lifetimes, such as `&mut dyn FnMut(&[u8])`.
Coercing a captureless closure to a function pointer can promote the pointer
with the other fields of a borrowed aggregate.
An `unsafe fn` coerces only to an `unsafe fn` pointer. Functions and
function pointers may use the `Rust`, `C`, `C-unwind`, `system` and
`system-unwind` ABIs, and `efiapi` on aarch64. Each ABI is a distinct
pointer type; coercions preserve the ABI and may weaken safety. All but
`Rust` use the C calling convention, and the `-unwind` ABIs behave like
their base under `panic=abort`. ABIs rustc rejects for the target get
rustc's errors. Functions and pointers of ABIs other than `Rust` do not
implement the `Fn` traits.
C-variadic declarations can also be reified as pointers, such as
`unsafe extern "C" fn(i32, ...) -> i32`. The variadic tail is part of
type identity and survives metadata round trips. Indirect calls apply the
same argument promotion checks as direct C-variadic calls.
Foreign function declarations are unsafe by default. A `safe fn` declaration
inside an extern block permits ordinary calls and safe function-pointer
coercions. The qualifier does not permit a function body or an unsafe qualifier.
C aggregate calls support repr(C) records and recursively nested fixed arrays
whose physical offsets, padding, size and alignment match Keel's natural layout.
Fieldless enums with an explicit C or integer representation cross calls as
their physical integer tag. Core `Option<fn(...)>` crosses as a nullable function
pointer, including unsafe function pointers. Thin references and transparent
wrappers around scalars, references, NonNull and NonZero use their scalar ABI.
Their core Option forms use the same scalar representation with zero for None.
Conversion at call boundaries keeps
Rust's decoded discriminant and payload representation private. These enum forms
also work inside supported C records. Other payload enums and custom option-like
enums remain unsupported.
Transparent structs with one admitted scalar field use that field's C ABI,
including integer extension, floating-point and pointer registers. Extra fields
must be alignment-one zero-sized markers. Wrappers around wide references,
unsupported enums or other aggregates remain unsupported. Conflicting declarations
of one external symbol retain each declaration's calling signature through typed
indirect calls when it differs from the module's canonical import.
Generic C definitions and indirect pointers use the same checks after
instantiation. Raw slice and string pointers cross C calls as address/length
aggregates, including returns and indirect calls. This matches rustc's lowering
of these FFI-unsafe types; it does not make them portable C declarations. Other
aggregate representations, vectors, other wide pointers and unnamed variadic
aggregate arguments reject before code generation. Ordinary
Rust calls retain their own aggregate convention. Calling either type works as calling the
function does; through a pointer, in constants and `const fn`s, is an
error, as in rustc. Function items and safe or unsafe pointers implement
`Copy` and `Clone` for every supported signature, without bounds on argument
or result types. Function pointers also implement
`PartialEq`, `Eq`, `PartialOrd`, `Ord` and `Hash` by address, without bounds on
argument or result types or on signature lifetimes. Function items require an
explicit pointer coercion before comparison or hashing.
Reification preserves represented input/output lifetime constraints. Methods with
owner lifetimes can coerce to a fixed pointer signature after checking the owner
obligations. Higher-ranked owner conversions still reject. Borrowed function
pointers autodereference at calls.
Non-callable trait objects inside pointer signatures retain their independent
object bound, explicit type arguments and associated equalities, including
generic and borrowed arguments. These arguments remain invariant. Inherited
equalities with unwritten region rows, trait lifetime arguments and region-bearing
callable objects remain unsupported in pointer signatures.
A pointer's parameters and result may name type aliases with lifetimes, as
in `fn(ParseStream<'a>) -> Result<T>` with `type ParseStream<'a> =
&'a ParseBuffer<'a>`: each stands for its declared type, with the lifetimes
written at the use (an elided one is one lifetime, as in rustc) and its
type arguments' regions. Aliases whose region-bearing type parameters are
left to defaults remain unsupported.
A tuple struct's or tuple variant's constructor is a function
too, as in rustc: its path not called (`Token::Num`, `Some`, `Wrapper`)
is a value of its own function item type (`fn(i64) -> Token
{Token::Num}`), which `.map(Some)` passes and which coerces to a
function pointer.

A static is one place in memory, initialized with its initializer's
value, evaluated at compile time as a constant's is (it may read other
statics, a `static mut`'s initial value included), and never dropped.
As in rustc, an immutable static may be read, borrowed (`&X`) and
passed by reference but not assigned or moved out of (E0594, E0507),
its type must be `Sync`, which rules out raw pointers (E0277), and a
`static mut` may be used only in `unsafe` code (E0133); edition 2024's
`static_mut_refs` lint, deny-by-default, rejects references to one,
explicit or made by a method call, so it is read and written by value.
A constant may read an immutable static's value only when its type has no
interior mutability; it cannot read a `static mut`'s value (E0080).

Core's `Send` and `Sync` propagate structurally through supported fields,
arrays, tuples, closures and PhantomData. Shared references require `T: Sync`
for either marker; mutable references require `T: Send` for Send and `T: Sync`
for Sync. Raw pointers do not receive either marker automatically, and Cell
and UnsafeCell are not Sync. Explicit unsafe implementations replace structural propagation,
including their generic obligations; shared statics use the same Sync rules.
A marker implementation may have lifetimes that no slot of its self type
has when only the types of its auto trait bounds name them, as
pin-project-lite's `impl<'__pin, T> Unpin for S<T> where
PinnedFieldsOf<__Origin<'__pin, T>>: Unpin` does: such a lifetime is
existential. Its region proof may instantiate that lifetime while retaining
requirements on the implementation's other arguments. A bound that names a lifetime other than `'static` is
not checked where it is written, as in rustc, so
`where (PhantomData<&'__pin ()>, PhantomPinned): Unpin` only keeps the
implementation from applying. Outlives bounds that the self type's fields
already require, `R: 'a` and `T: 'a` in lock_api's `unsafe impl<'a, R:
RawMutex + Sync + 'a, T: ?Sized + Sync + 'a> Sync for MutexGuard<'a, R,
T>`, are met by every instance and are accepted too. Explicit static bounds on
type parameters, as in `impl<T: ?Sized, A: Allocator + 'static> Unpin for Box<T, A>`,
are also supported. The allocator must satisfy that bound; the pointee need not
be static or Unpin. Body uses, trait arguments, associated outputs and method
compatibility checks retain the selected implementation's prerequisite.
Explicit marker impls may specialize header lifetimes or carry additional
outlives bounds. Each use checks the selected header and its prerequisites,
including static object lifetimes and repeated lifetime parameters. Custom auto
traits remain unsupported. Recursive structural proofs are conservatively
depth-limited; no threading APIs are implied by these markers.
`Unpin` also propagates structurally. `PhantomPinned` prevents that propagation;
references, raw pointers, Box, Rc, Arc and Arc's Weak remain Unpin regardless of
the payload. Owned fields and PhantomData retain their payload requirements.
The marker support does not provide `Pin` APIs.

`UnwindSafe` and `RefUnwindSafe` propagate separately through owned fields and
shared references. Mutable references are not `UnwindSafe`; `Cell` and
`UnsafeCell` are not `RefUnwindSafe`. Owning containers, atomics and poisoned
locks retain their standard marker contracts. `AssertUnwindSafe` supplies the
explicit assertion wrapper, its consuming callable implementation and pinned
`Future` forwarding without an `Unpin` requirement. These
markers do not provide `catch_unwind` or a panic-unwinding runtime.

Every program can use flux's own `core` library, which has the parts of
Rust's that flux supports so far: the integer types' constants (`MIN`,
`MAX`, `BITS`) and methods: `abs`, `pow`, `count_ones`, `rotate_left`
and the others of bits and signs, the `checked_`, `wrapping_`,
`saturating_` and `overflowing_` arithmetic, `div_euclid` and
`rem_euclid`, `ilog2`, `ilog10`, `ilog`, `isqrt`, `midpoint`,
`next_power_of_two`, `div_ceil`, `next_multiple_of`, `swap_bytes`,
`reverse_bits` and the byte-order conversions (`to_le_bytes`, ...), all
`const` and panicking or overflowing in constants as rustc's do,
`core::fmt::{Debug, Display, Formatter, Arguments, Write, Result,
Error, Alignment, DebugStruct, DebugTuple, DebugList, DebugSet,
DebugMap, write}` as rustc's (`Debug` for the integers, `bool`,
`char`, `str`, `()`, raw pointers, references, slices, arrays, tuples,
`Option`, `Result`, `Ordering`, `CStr`, `Utf8Error` and the ranges;
`Display` for the integers, `bool`, `char`, `str`, `Arguments`,
`Utf8Error`, `Location` and references; `LowerHex`, `UpperHex`,
`Octal`, `Binary`, `LowerExp` and `UpperExp` for the integers, and
`Pointer` for pointers and references; `Formatter`'s `pad`,
`pad_integral`, `write_str`, `write_fmt`, the options' accessors and
the `debug_*` builders, whose `field` and `entry` take `&dyn Debug`,
as rustc's do), `core::panic::Location`
(`caller`, `file`, `line`, `column`),
`core::hint::black_box`, `core::hash::{Hash, Hasher, BuildHasher,
BuildHasherDefault}` (`Hash` for the integers, `bool`, `char`, `str`,
`()`, tuples, arrays, slices, references, raw pointers and `core`'s
types; each value makes the same calls of its hasher's `write_*`
methods as rustc's, a `str` its bytes then `0xff` through `write_str`,
a slice its length through `write_length_prefix` then its elements, all
at once for integers, so a program's hasher gives rustc's hashes),
`core::cell::{Cell, RefCell}` (both are invariant in their payload; a `RefCell`'s loans are counted, and
a conflicting `borrow` or `borrow_mut` panics with rustc's message, at
its caller; `Ref<T>` and `RefMut<T>` implement `Deref`, and `RefMut<T>`
also implements `DerefMut`, with references tied to the borrowed guard;
slice and str guard targets are supported; guards implement Debug when their
possibly unsized target does. `Ref::map` transfers a shared loan to a projected
value without releasing it; a panicking projection releases the original loan.
`Ref::map_split` and `RefMut::map_split` keep the
cell borrowed until both projected guards are dropped. `Cell<T: ?Sized>` supports
`get_mut`, `as_ptr` and `from_mut`. Cells with supported Debug payloads, `BorrowError`
and `BorrowMutError` also implement Debug),
`core::cell::OnceCell<T>` supports const construction and runtime `get`,
`get_mut`, `set`, `get_or_init`, `take` and `into_inner`, plus Default, Clone,
From and Debug. It is Send when T is Send and is never Sync. Initializer panics
do not publish a value; reentrant initialization panics without replacing the
inner initializer's value. Flux runtime panics abort.
`core::cell::LazyCell<T, F>` supports const construction, shared and mutable
forcing, noninitializing access, Default, From and Debug. An initializer runs
at most once. A panic poisons the cell, and later attempts to force it panic.
`core::cell::UnsafeCell<T: ?Sized>` supports runtime `get` and `get_mut`,
including slice/str payloads. Const `new` and runtime `into_inner` require sized
payloads. It preserves payload size/alignment,
suppresses niches, is invariant in `T`, and is Send when `T: Send`. Owned
`get` may be called in const functions. Owned UnsafeCell borrowing during
constant evaluation and the other const accessors remain unsupported; represented genuine static addresses retain the earlier static
borrow support. Structural unsizing preserves slice metadata.
`core::sync::atomic`, reexported through `std::sync::atomic`, provides signed and
unsigned integer atomics from 8 through 64 bits, machine words, booleans and thin
pointers. Construction and unsafe `from_ptr` views are const. Runtime operations
include load/store, exclusive get_mut/into_inner, strong/weak compare-exchange,
swap, `fetch_update`, `try_update`, and `update`. Integer atomics additionally provide wrapping add/sub,
bitwise and/or/xor/nand, and signed or unsigned min/max. Booleans provide the
bitwise updates. Pointer CAS retains pointer-typed values; fat pointer atomics
remain unsupported.

Shared accesses use matching-width native loads/stores and CAS. Existing native
add/sub paths remain; the additional updates use CAS retry loops. All fifteen
valid CAS ordering pairs are accepted without weakening either order. Invalid
orders panic at the caller. Weak CAS uses strong CAS, which is permitted.
The wrappers retain their byte size and alignment. Native comparisons cover
adjacent storage, old values, signed comparisons, pointer values, atomic views,
all valid ordering pairs and a four-thread halfword update loop. Thin raw
pointers also implement PartialEq and Eq, including inside Result.
Other atomic APIs, 128-bit atomics, const get_mut/into_inner and compiler_fence
remain unsupported. The target advertises atomic cfgs for 8, 16, 32, 64 and pointer
widths, not 128.
`std::sync::Once` supports `new`, `is_completed`, `call_once` and
`call_once_force`. Like OnceLock, it blocks callers during initialization and
deadlocks when it is reentered. Poisoning and force recovery are checked with the
actual implementation under a host unwinding runtime; Flux panics still abort.
`std::thread::current().id()` returns a stable, process-unique `ThreadId`,
including for externally created threads. IDs are not reused after thread exit.
The current thread handle supports cloning and identity queries, not parking.
`std::sync::OnceLock<T>` supports sized payloads with `new`, `Default`,
`get`, `get_or_init` and destruction. `get` does not wait during initialization;
`get_or_init` blocks until one initializer publishes its payload with
release/acquire ordering. Reentrant initialization deadlocks. Flux panics
abort; a reset guard permits retry when testing the implementation under
host unwinding. Empty cells support static construction. `Vec<T>` and
`Box<T>` supply owning-container Send/Sync implementations with the corresponding
element bounds, including unsized Box payloads.
`std::sync::LazyLock<T, F>` supports `new`, `Default`, dereferencing and `force`.
Named functions and closures work as static initializers. Closures in
constants, statics and inline consts retain runtime bodies and ordinary capture
and unsafe checks; construction and noncapturing pointer coercions are
const-evaluated. Calling a closure during const evaluation remains rejected.
`Mutex` and `RwLock` provide locking guards and `get_mut` for supported
possibly unsized payloads, including slices and str. Const construction,
`into_inner` and Default retain their sized payload requirements. The locks
also provide poison queries and clearing, PoisonError and LockResult. Waiters spin
briefly, then sleep in the kernel (`__ulock_wait` on macOS, futexes on Linux);
fairness and recursive locking are not provided.
Guard destruction releases locks. Poisoning follows the abort-only runtime;
the library implementations also have host-unwinding tests. Scoped thread
creation is described below.
`alloc::sync::{Arc, Weak}`, reexported through `std::sync`, support sized
payloads with atomic reference counts: `Arc::new`, cloning, dereferencing,
`downgrade`, `ptr_eq`, `Weak::new` and `upgrade`. Last-strong destruction and
last-weak deallocation are separate. Slice payloads support ownership from
`Vec<T>` and `FromIterator<T>` without requiring `T: Clone`; allocation layout
is retained until the final weak owner is dropped. The trusted alloc
`Arc<[T; N]>` coerces to `Arc<[T]>` by moving ownership and retaining the same
header and data allocation; explicit coercion casts are also accepted.
This does not add coercion through `&Arc` or `&mut Arc`, Weak unsizing,
trait-object owners, uniqueness APIs or a Flux threading runtime.
`core::ptr::{addr_of, addr_of_mut}`,
`core::default::Default` (in the prelude) for the integers, `bool`,
`char`, `&str`, `&[T]`, `&mut [T]`, `&CStr`, `()`, `Option`, tuples of up to twelve elements and `Range`,
`core::mem::{drop, swap, replace, take}` (`drop` also in the prelude;
`swap` and `replace` are not `const` yet, as rustc's are),
`core::convert::{identity, From, Into, TryFrom, TryInto, AsRef, AsMut,
Infallible}`,
`core::marker::{Sized, Copy}`, `core::clone::Clone` (as `Copy`,
`PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Debug` and `Default`, for
tuples of up to twelve elements, comparing them element by element as
rustc's do: `==`, `<` and the others work on tuples, by reference too),
the operator
traits of `core::ops` with `Drop`, `Deref` and `DerefMut` (implemented
for references), `core::cmp::{PartialEq, Eq,
PartialOrd, Ord, Ordering, max, min}`, `core::option::Option` and
`core::result::Result`, `core::char` (`from_u32`, `from_digit`),
`core::str` (`from_utf8`, `Utf8Error`, `Utf8Chunk`, `Utf8Chunks`, `Chars`, `CharIndices`,
`Bytes`), `core::ffi` (`CStr`, `FromBytesWithNulError`,
`FromBytesUntilNulError`, `c_char`, `c_int` and C's other integer
types) (`Sized`, `Copy`, `Clone`, `Drop`, `PartialEq`,
`Eq`, `PartialOrd`, `Ord`, `From`, `Into`, `TryFrom`, `TryInto`,
`AsRef`, `AsMut`, `FromIterator`, `Extend`, `Option`, `Some`, `None`,
`Result`, `Ok` and `Err` in the prelude, as in rustc's 2024 prelude). `Ord` gives every type that implements
it, the integers included, `cmp`, `max`, `min` and `clamp`, and
`Ordering` has `is_eq`, `is_ne`, `is_lt`, `is_gt`, `is_le`, `is_ge`,
`reverse`, `then` (`const`, as in rustc) and `then_with`, with
`cmp::{max_by, min_by, max_by_key, min_by_key}`, and `cmp::Reverse`,
which orders the other way round (`sort_by_key(|x| Reverse(x.n))`).
`bool` has `then_some` and `then`. `From` converts each type
from itself, `bool` to the integers, and integers to the wider ones
that hold all their values, `u8` to `char` and `char` to `u32` and
wider, and `T` to `Option<T>`, as in rustc, and every type converts
`Into` those that convert from it. `TryFrom` (and `TryInto`, from it)
converts between every other two integer types, giving
`core::num::TryFromIntError` where the value does not fit (with its
`core::num::IntErrorKind`, `PosOverflow` or `NegOverflow`, shown as
rustc shows them; the enum is not `#[non_exhaustive]` yet, so a `match`
on it need not have a wildcard arm, which rustc requires), `u32` to
`char` (`core::char::CharTryFromError`) and `char` to `u8` and `u16`
(`TryFromCharError`), and, with `Infallible`, wherever `From` does.
`AsRef` and `AsMut` give slices of arrays and slices, `str` and its
bytes of a `str`, and see through references. `Option` has `is_some`,
`is_none`, `unwrap`, `expect`, `unwrap_or`, `ok_or`, `and`, `or` and
`xor`; `Result` has `is_ok`, `is_err`, `ok`, `err`, `unwrap`, `expect`,
`unwrap_err`, `expect_err`, `unwrap_or`, `and` and `or`, plus unsafe
`unwrap_unchecked` and `unwrap_err_unchecked`. These unchecked methods require
the corresponding variant and move its payload; using the wrong variant is
undefined behavior. They are not supported in constants. Both enums implement
`Clone`, `Copy`, `PartialEq`, `Eq`, `PartialOrd`
and `Ord` as rustc's do. As in rustc, constants may call `is_some`, `is_none`, `unwrap`,
`is_ok` and `is_err`, and the others are reported as unstable there.
Of the methods that take closures, `Option` has `map`, `map_or`,
`map_or_else`, `and_then`, `or_else`, `unwrap_or_else`, `filter`,
`ok_or_else`, `is_some_and`, `is_none_or`, `inspect` and `zip`, and
`Result` has `map`, `map_err`, `map_or`, `map_or_else`, `and_then`,
`or_else`, `unwrap_or_else`, `is_ok_and` and `is_err_and`. `Option`
also has `as_ref`, `as_mut`, `take`, `take_if`, `replace`, `insert`,
`get_or_insert`, `get_or_insert_with`, `get_or_insert_default`,
`unwrap_or_default` (as `Result` has) and `iter`, `copied` and `cloned`
of an `Option<&T>` (`const` where rustc's are, except `take` and
`replace`, which flux's constant evaluation cannot run yet), and is
`IntoIterator`, by value and by reference. Anything else in
`core` is reported as not supported yet. A bounded `std` facade
reexports implemented `core` and `alloc` APIs; see
[library/std/README.md](../library/std/README.md) for its scope.
The I/O facade preserves platform error categories, but does not yet gate the
Rust-unstable `ErrorKind` names `FilesystemLoop`, `InProgress`,
`TooManyOpenFiles`, `InputOutputError` and `Uncategorized`. Naming those variants
is a known stable-Rust compatibility exception.
Source library roots may use `#![no_std]`: they receive core's prelude,
without implicit std or alloc types or printing macros. Explicit `extern
crate alloc` and `extern crate std` opt into those libraries. Freestanding
executables remain unsupported; no_std executable roots require explicit
std. Outer attributes in the namespaces of the tools rustc registers
(`clippy`, `rustfmt`, `miri`, `rust_analyzer`) are accepted and ignored;
inner ones need the unstable `custom_inner_attributes`, as in rustc.

flux's `alloc` library has heap memory, through C's `malloc`, `realloc`
and `free` (`alloc::alloc::{alloc, alloc_zeroed, dealloc, realloc,
handle_alloc_error, Layout}`; failing to allocate aborts), and the
types that own it, which the program's prelude has as rustc's `std`
prelude does: `Box<T>` (`new`, `into_raw`, `from_raw`, `leak`,
dereferenced as rustc's built-in box is, so `*b` and its fields may be
moved out of, the rest dropped and the memory freed with the box, and
`*b` is mutable where `b` is; dropping it drops the value then frees
it; `Deref`, `DerefMut`, `Clone`, comparisons, `Debug`, `Display`,
`Default`, `From<T>`),
`Vec<T>` (`new`, `with_capacity`, `push`, `pop`, `insert`, `remove`,
`swap_remove`, `truncate`, `clear`, `retain`, `dedup`, `resize`,
`extend_from_slice`, `append`, `split_off`, `reserve`,
`reserve_exact`, `shrink_to_fit`, `shrink_to`, `len`, `capacity`,
`as_ptr`, `set_len`, `from_raw_parts`, `drain`; `Deref` to `[T]`, so
slices' methods work on it; `Index` and `IndexMut` by `usize` and
ranges, panicking at the brackets with rustc's messages, as `insert`,
`remove` and `split_off` do at their calls; `IntoIterator` by value,
by reference and mutably; the owning iterator is Send when T is Send and Sync
when T is Sync; `FromIterator` and `Extend`, so `collect`
makes one, with the capacities rustc's specializations give (exactly
the length of an iterator whose length is known, rustc's
`TrustedLen`, which flux's iterators say through a hidden method in
place of specialization; else room for the first item and the rest of
the lower bound); `Clone`, comparisons with vectors, slices and
arrays, `Debug`, `Default`, `From<&[T]>` and `From<[T; N]>`), whose
`capacity()` grows as rustc's `RawVec` grows it and whose elements drop
in order, `vec![a, b, c]` and `vec![x; n]`, and `String` (`new`,
`with_capacity`, `from`, `push`, `push_str`, `pop`, `insert`,
`insert_str`, `remove`, `truncate`, `clear`, `split_off`, `from_utf8`,
`from_utf8_lossy`,
`into_bytes`, `as_str`, `Deref` to `str`, comparisons with `String`,
`str` and `&str`, `+` and `+=` with `&str`, `Clone`, `Debug`,
`Display`, `fmt::Write`, `FromIterator` and `Extend` of `char`s, `&str`s
and `String`s), with `format!` (rustc's capacity estimate, literals a
plain `{}` shows written into the format string as rustc does),
`ToString` for every `Display` type (with the room rustc's
specializations make: exact for text, the most digits of an integer),
`ToOwned` (`str` to `String`, `[T]` to `Vec<T>`), and slices' `to_vec`
and `repeat`. `Cow<'a, B>` supports borrowed/owned forms, `Deref`, `Borrow`,
`Clone`, `Debug`, `Display`, `to_mut` and `into_owned` where their bounds hold.
`ToOwned::Owned` must implement `Borrow<Self>`. Lossy UTF-8 conversion borrows
valid input and replaces each invalid sequence with U+FFFD in owned storage.
References to generic ADTs imply outlives requirements for associated types
stored in their fields, including `Cow`'s owned form.
`Box<T>` may hold an unsized value: `Box<[T]>` and
`Box<dyn Tr>` from `Box<[T; N]>` and `Box<T>` where one is wanted
(rustc's `CoerceUnsized`), `Vec::into_boxed_slice`, `into_vec` and
`From<Vec<T>>`, dropped through the vtable's drop function and freed
with the size it records; `core::mem::{size_of_val, align_of_val}`,
`Layout::for_value` and `ptr::drop_in_place` take unsized values too.
`Box::<[T]>::new_uninit_slice(len)` allocates checked, aligned storage as
`Box<[MaybeUninit<T>]>` without initializing or dropping `T`. Empty and
zero-sized slices retain their requested length; slots must be initialized
before reading their contents. Slice destruction skips element traversal when
the element type needs no drop; dropping zero-sized elements still runs their
destructors.
Boxed slices support `Clone` and `FromIterator`; boxed strings support
`From<&str>` and `Clone`. `core::borrow::{Borrow, BorrowMut}` are also
reexported through `alloc::borrow` and `std::borrow`; String borrows as
`str`, and slices of `Borrow<str>` values support string `join`. String,
Vec and Box implement `Hash` when their contents do. Raw-pointer `Hash` and
`core::ptr::hash` include the address and, for wide pointers, the slice length
or vtable address. Hashing does not read the pointee.

`alloc::collections::BTreeMap`, also reexported through `std::collections`,
supports const `new`, bound-free `Default`, `is_empty`, heterogeneous
`get`/`get_mut`/`contains_key`, `insert`, `remove`/`remove_entry`,
`first_key_value`, ordered `iter`/`keys`/`values`, borrowed and owned iteration,
entry insertion/mutation, `FromIterator`, equality, Debug, and `Clone` for
cloneable keys/values without an `Ord` bound. Replacement
retains the original key; maps built from iterators keep the last of equal
keys, as std's do. Storage is a B-tree like std's, with up to 11 entries per
node, and every node is an allocation of its own that is freed with its last
entry. Drops and clones visit entries in key order, as std's do. Range and allocator APIs, remaining entry conveniences,
and `String::drain` remain unsupported. Collecting an owning iterator does not
reuse its source allocation as rustc sometimes does, so capacities can differ in those
cases; a panic inside `alloc` that rustc reports at its own
source (`swap_remove`, `drain` out of range) is reported at flux's.

`BinaryHeap::peek_mut` returns a guard that restores heap order after mutation.
`PeekMut::pop` removes its current element. Forgetting an unmodified guard keeps
the heap intact; forgetting a modified guard leaks the hidden tail, as in rustc.
`PeekMut` is available through both alloc's and std's `collections::binary_heap`.
Integer `Wrapping` values support owned bitwise operations, wrapping shifts by
`usize`, and arithmetic, bitwise and shift assignment operators.

`core::ops` has the `Fn`, `FnMut` and `FnOnce` traits (in the
prelude), which bounds name as `Fn(A, B) -> C` (the angle-bracket
form, and parentheses on other traits, are errors, as in rustc), and
the range structs `Range`, `RangeInclusive`, `RangeFrom`, `RangeTo`,
`RangeToInclusive` and `RangeFull`, with `contains`, all `RangeBounds`
(with `Bound`, as `(Bound<T>, Bound<T>)` is too). `core::iter` has
`Iterator` (in the prelude) with `next` and the provided methods
`size_hint`, `rposition`, `count`, `last`, `nth`, `step_by`, `chain`, `zip`, `map`, `for_each`,
`filter`, `filter_map`, `enumerate`, `skip_while`, `take_while`,
`skip`, `take`, `fold`, `all`, `any`, `find`, `find_map`, `position`,
`max`, `min`, `max_by`, `min_by`, `max_by_key`, `min_by_key`, `rev`,
`sum`, `product`, `eq`, `size_hint`, `reduce`, `rposition`, `by_ref`,
`copied`, `cloned`, `flat_map`, `flatten`, `peekable` (with `peek`,
`peek_mut`, `next_if` and `next_if_eq`), `scan`, `map_while`,
`inspect`, `cycle` and `fuse`; `DoubleEndedIterator` (`next_back`,
`nth_back`, `rfind`, `rfold`), which the adapters implement where rustc's do;
`ExactSizeIterator` (`len`, in the prelude), for the slice, array and `Option`
iterators, the ranges of rustc's types and the adapters that keep it;
`IntoIterator`, which every iterator implements; `FromIterator`,
which `collect` builds through (for the program's types, `()`, pairs
of `Default + Extend` collections, and `Option` and `Result` of a
collection, which stop at the first `None` or `Err`), and `Extend`
(`unzip` and `partition` build with it); `Sum` and `Product` for the
integers, references to them, and `Option`s and `Result`s of them; and the iterators
`empty`, `once`, `once_with`, `repeat`, `repeat_with`, `repeat_n` (the
value's clones, then the value itself), `successors` and `from_fn`. Every adapter's
`size_hint` is rustc's, and the consumers and adapters that fold in
rustc's `core` (`count`, `last`, `for_each`, `sum`, `max`, ... and
`map`'s, `filter`'s, `chain`'s, ... `fold`s) fold here too, so their
closures run as often as in rustc. rustc specializes `Zip` and `eq`
for its `TrustedLen` and `TrustedRandomAccess` iterators (ranges,
slice, array, `str::bytes` and chunk iterators, flattened arrays, the
sources above, and adapters of them), pulling no item the other side
cannot pair; flux's `core` marks the same iterators with hidden
associated constants of `Iterator` (and arrays with one of
`IntoIterator`), which its `Zip` and `eq` test, so they behave alike;
marked `#[rustc_specialization]`, they leave `Iterator` dyn
compatible.
`&mut I` is an iterator where `I` is. The ranges of
integers are iterators (`Range`, `RangeFrom` and `RangeInclusive`, the
first and last from both ends). `try_fold`, `try_for_each` and
`DoubleEndedIterator::try_rfold` take a closure that returns an
`Option`, a `Result` or a `ControlFlow` (`core::ops`, with `is_break`,
`is_continue`, `break_value`, `continue_value`, `map_break` and
`map_continue`), and stop at the first `None`, `Err` or `Break`, which
they return. `for pat in head { body }` is
rustc's `match IntoIterator::into_iter(head) { mut iter => loop {
match Iterator::next(&mut iter) { None => break, Some(pat) => body }
} }`, so values are dropped as in rustc: the item's bindings at the end
of each iteration, the iterator when the loop ends, and the head's
temporaries after it. Its pattern must be irrefutable (E0005), its
body `()`, and `break` in it has no value (E0571).

A closure's parameter and return types come from its annotations,
from the `Fn`-family bounds of the parameter it is passed to (which
also fix which of the traits it implements), or from its body and
calls; it is inferred with the body around it, as in rustc. It
captures what its body uses of the bindings around it as rustc's
edition-2021 rules say: each place it uses (`x`, `s.a`, `*r`) by
shared reference, by mutable reference if it changes it, or by value
if it moves it, all by value with `move` (cut at the first
dereference); a place used whole and in part is captured whole. It is
`FnOnce` if it moves what it captures out, `FnMut` if it changes it,
and `Fn` otherwise. It implements `Copy` when every capture is `Copy`, and
`Clone` when every capture is `Clone`. Cloning invokes each capture's `clone`,
including custom implementations on `Copy` types. The borrow
checker treats a closure as holding the borrows of what it captures,
for as long as it, or any value it is moved into (an adapter like
`Map`, a struct, a call's result), may be used, with rustc's messages.
Implicit shared-reference argument capture is less precise in some cases:
a closure reading `self.shared` can retain a borrow of that reference field
instead of copying its shared reference. Passing that closure into a method
that mutably borrows `self` can therefore reject valid Rust. Explicitly copying
the shared reference to a local before constructing the closure avoids that
overlap. This capture-precision case remains unsupported.
A closure implements other traits through blanket `impl` blocks, as
any type does (`impl<F: FnMut(char) -> bool> Pattern for F`).
`Box<F>` forwards the `Fn` traits of `F`, including owning calls to
`Box<dyn FnOnce(...) -> T>`. An owning call moves the captured value out,
frees its allocation, and invokes it once. Borrowed `Fn` and `FnMut` calls
keep the box available for subsequent calls. A bare `dyn FnOnce` value
cannot be moved out of a reference or called by value.
Safe function items and pointers implement the `Fn`-family traits too,
so they may be passed where closures are, and a closure that captures
nothing coerces to a function pointer of its signature (one that
captures is E0308, as in rustc).
Closures are returned as `impl Fn` (below); they cannot be `async`,
nor appear in constants or `const fn`s; calls of
`Fn::call` and the other methods by name, and `impl Fn for S`, are
unstable in rustc and not supported. A closure may return or keep
references to what it captures or is given. Passed to a generic
function, it gets the lifetimes the callee's `Fn`-family bounds say
its parameters and result have, as rustc's closure signatures do:
`Self::Item` of `map`'s `F: FnMut(Self::Item) -> B` is the iterator's
items, which it may return or keep, while a reference the bound
writes (`&Self::Item` of `filter`) is any lifetime at each call,
which nothing else may outlive (E0521, "lifetime may not live long
enough"). As in rustc, one whose parameters' written types have
references, and whose signature no bound gives, may not let them
outlive the call ("lifetime may not live long enough").

`impl Trait` in a function's parameter type (`f: impl Fn(i32) ->
i32`, `it: impl Iterator<Item = impl Copy>`) is an anonymous type
parameter with those bounds, after the function's others, as in rustc:
generic arguments give only the others (E0107), and `use<..>` is not
allowed there. In the return type of a free function or an inherent
method (`-> impl Iterator<Item = u64>`, `-> impl Fn(i32) -> i32 + '_`,
`-> Option<impl Fn()>`), it is an opaque type: callers see only its
bounds (its methods, calls of it, `for` loops over it, and `Copy` or
`Clone` only if a bound says so), while its body decides the type it
hides, which must meet them (E0277, E0271), be the same for every
return (E0308), and not contain itself (E0720); a body that only calls
itself hides `!`. A closure returned so gets its signature from the
`Fn` bound. Opaque types capture all type and const parameters. Edition 2024
also captures every lifetime in scope, including elided ones. Trait-method
opaque returns capture all lifetimes in every supported edition. Older-edition
free and inherent functions capture only lifetimes occurring in the opaque's bounds, including explicit
trait lifetime arguments, reference-bearing type arguments and associated
type equalities. Each written bound retains its own region rows; hidden-type
checking and caller obligations use the same occurrence rather than borrowing
an erased-equal bound's lifetimes. Ordinary opaque associated equalities
use the declaring bound's original owner/type-input rows and output capture
map. Repeated erased-equal bounds are accepted only when their input domains
and output rows are identical or already proven equal. Distinct captured
owner lifetimes, and mixtures of fixed/static and captured owner lifetimes,
remain an explicit ambiguity boundary when more than one occurrence fits.
This includes Rust's accepted static-first ordering of mixed-domain bounds;
Flux does not emulate that order-sensitive inference by choosing one bound.
The definition-site edition of the `impl` token controls this
rule when macros cross crate editions. Explicit `use<'a, T>` lists override
implicit captures and must name every type and const parameter: where it is
used, what they borrow stays borrowed, and its hidden type may borrow
only them (E0700, E0597, E0373, as in rustc), and only for as long as
its `+ 'a` bounds and what its bounds say associated types are
(`Item = &'a T`, elided lifetimes as in the return type) say. Auto
traits follow the inferred hidden type and its captures. This does not expose
ordinary hidden-type traits such as `Copy` or `Clone` without declared bounds.
Trait methods support opaque returns inside tuples and generic return types, including generic methods,
default bodies and concrete return-type refinement. Implementations retain the
promised trait bounds, associated-type equalities and represented lifetime
contracts. Generic callers keep the output opaque; concrete instances select the
implementation before revealing its hidden type. Output-equality inputs that carry their
own region slots remain unsupported. Explicit outlives promises are checked
conservatively against the implementation's captured slots.
An opaque associated output such as `-> impl Iterator<Item = impl Copy>` has
its own hidden type and lifetime captures. The compiler checks the output's
bounds when selecting the iterator's actual `Item`. Rust rejects `impl Trait`
inside a positional argument of another `impl Trait` or in the inputs or return
of a parenthesized `Fn` bound. Field types, type aliases and associated type
definitions retain their unsupported diagnostics.

References may be anywhere a value may: parameters, return values
(`fn first(&self) -> &T`, `Option<&T>`), fields of structs and enums
(`struct Parser<'a> { src: &'a [u8] }`), tuples, other references,
`mut` bindings, `break` values, and constants and statics (`const P:
&[i32] = &[2, 3];`, shared ones only). Lifetimes are written as in
Rust: parameters on functions, structs, enums and `impl` blocks with
their bounds (`<'a, 'b: 'a, T: 'a>`, `where 'a: 'b`), `&'a T`, `&'a
self`, `'static`, `'_` and lifetime arguments (`Parser<'a>`), with rustc's elision rules for function signatures
(E0106 with rustc's help where they find nothing), `impl` headers,
constants and statics, and its errors for undeclared, outer, reserved
and unused lifetimes (E0261, E0401, E0262, E0637, E0392) and wrong
numbers of lifetime arguments (E0107, E0747). The bounds of functions
and `impl` blocks may name lifetimes in what they say associated types
are (`I: Iterator<Item = &'a T>`). Traits with one lifetime parameter and
required safe methods are supported when their complete signature profile is
represented, including `AstNode<'t>` and region-free supertraits. A separate
family profile admits one-owner-lifetime traits with associated families, safe
default methods and method-local lifetime parameters when their complete rows
can be reconstructed. Owner/method type parameters, unsafe methods, dynamic,
opaque and function-pointer signature types, and region-bearing supertrait edges
remain outside that family profile. A safe-method profile also admits borrowed
receivers and Copy by-value receivers, safe default bodies and method-local type
parameters with represented region-free trait bounds. It reconstructs signatures,
region rows, predicates and outlives requirements before admission.
A generic-method profile additionally admits static methods, Sized by-value
receivers, unsafe methods, method-local lifetimes and `?Sized` type parameters,
anonymous argument parameters, Fn-family callback bounds, closed function
pointer signatures, ordinary associated outputs, and method bounds such as
`D: Reader<'de>` or
`V: Visitor<'de, Value = &'de str>`. It reconstructs the full signature,
owner/local region namespace, bound occurrence rows and projection equalities.
This profile also admits unsafe traits and `Self: 'a` requirements when all
method contracts can be reconstructed. Implementation and caller checks still
prove those requirements.
Type-parameter owner outlives bounds such as `K: 'a` retain the owner's stored
requirements in every method contract.
Ordinary associated outputs may carry lifetime-bearing trait bounds and
associated equalities, such as `type Variant: Access<'de, Error = Self::Error>`.
Admission reconstructs the output's owner namespace, bound rows and equality
rows and checks the saved erased and region-bearing contracts together.
Trait-owned type parameters, region-free predicates and defaults are admitted
when those same contracts reconstruct. Written trait uses must satisfy explicit
bounds on their type arguments and the implicit `Sized` requirements. This is
checked in function/impl/nominal bounds, supertraits, associated outputs and
projection uses, using caller equalities and sizing information. Generic defaults
remain conditional until selected by a use; invalid concrete defaults reject at
the declaration. Forming a trait object does not itself prove its argument bounds;
method calls retain their own obligations, following Rust.
Lifetime-bearing owner predicates, owner projection equalities and combining
this profile with GATs remain outside this admission boundary.
Impl compatibility, body checking and caller borrow obligations remain required.

Functions, impls and nominal structs/enums can name lifetimes in tracked trait
bounds, including `R: ReadRef<'data>` and `T: From<&'a Q>`. Trait lifetime arguments
and regions inside trait type arguments remain separate and invariant when proving
an obligation. Conflicting repeated lifetime-bearing type-argument rows are
diagnosed. References in
bounds need an explicit lifetime (E0637). Nominal contracts are checked at
construction, in signatures and nested declarations, and when an explicit type
argument forms a type. An unused type alias remains lazy; using it enforces the
expanded type's bounds. Unsupported trait-declaration/supertrait edges and
unrepresented higher-ranked opaque bounds retain explicit gates. Nominal lifetime contracts
inside function-pointer signatures, and declaration equalities needing unrepresented
owner/family projection input rows, also reject explicitly. Other existing use-site
restrictions still apply.
Storing a type parameter also uses parameters determined by its associated
equalities, such as `struct Always<T, F: Fn() -> T>(F)`. Ordinary trait arguments
and circular equalities without a stored input do not satisfy this use rule.
An unconditional impl can determine an associated output even when the caller
also names its trait bound. A merely possible conditional impl keeps that output
abstract.
Projection occurrences such as `A::Error` retain the trait-owner lifetimes from
their written bounds in impl headers, associated definitions, predicate subjects,
trait arguments and local type annotations. Associated-value selection proves
those same lifetime arguments against the impl header. A trait's own owner row applies only to its
`Self` type; another generic parameter cannot inherit that row. Missing or
inconsistent selection metadata rejects explicitly. This does not widen the
trait declaration profiles described above.
Selection inputs do not become stored output regions: `S::Out: 'static` does
not imply that the lifetime argument in `S: Source<'a>` is `'static`. References
and nominal types containing a projection preserve the same distinction. Calls
can use a signature's outlives fact when all of the projection inputs match.
Explicit type-outlives bounds on lifetime-bearing projections remain unsupported
until their selected output rows can be enforced at callers; this includes
qualified spellings and nested projection subjects.
Lifetimeless traits may require `Self: 'static`, including the colon form
`trait Pod: Copy + 'static`. This contract propagates through represented
supertraits and is enforced on implementations and callers. Named-lifetime
supertrait edges remain outside this subset.
Static outlives requirements of well-formed function parameter/result types and
impl header types are available inside those declarations. Callers must still
prove those requirements. A requested trait bound's other type arguments do not
become assumptions merely because the bound requires them to outlive a lifetime.
A known formation-check gap remains for discarded static-bounded aggregates:
`struct U<T: 'static>(T);` followed by `let _ = U(&local);` can be accepted even
though rustc rejects it. Signature and caller checks do not cover this case yet.
Local `let` annotations can require `'static`, including nested reference
and ADT types, aliases and defaults. The borrow checker enforces this on
initialization, destructuring, later assignments and branches. Named body
lifetime annotations (`let x: &'a i32`) retain their enclosing function's binder,
including inside nested closures. Passing closure requirements to another
function still needs a represented lifetime substitution. Unrepresented
lifetime-qualified associated projections remain unsupported. Function pointers
have the bounded canonical lifetime support described above; family-region
recipes remain unsupported.
Direct function and method calls accept named, impl-owned and static lifetimes
inside written type arguments, such as `nth_child::<Expr<'t>>(node)`.
The borrow checker enforces these written regions and their well-formedness
constraints, including when the return value is unused. Function-owned closures
retain these written type argument rows, including in nested closures.
Function-item values remain unsupported; general named local
annotations are outside this extension.
Direct trait calls on a qualified reference type, such as
`<&'a Self>::try_from(value)`, preserve the written Self lifetime row too.
Named inherent reference paths and function-item values remain unsupported.
Constructor paths may write lifetimes and lifetime-bearing type arguments:
`Scope::<'env> { .. }`, `Pair::<'a, T>(x, y)`, `E::<'a>::A`,
`Some::<&'a u8>(x)`. As in rustc, the constructed value has exactly the
written type, which the borrow checker relates invariantly, and then may
become a subtype where it is used. The type before an associated function
may write them too: `Scope::<'a>::new(x)`, `Vec::<&'a mut [T]>::new()`,
`Holder::<'a>::default()`. They fix the lifetimes of the inherent `impl`
block's self type, or of a trait method's `Self`, for that call. A direct
call through a trait path may write the trait's lifetimes,
`<T as Arbitrary<'a>>::arbitrary(u)` or `Arbitrary::<'a>::arbitrary(u)`:
they fix the trait's lifetimes in the callee for that call. A wrong count
of lifetime arguments is E0107. An inherent impl with no owner bounds beyond
`Sized` or `?Sized` can supply a constant for a fully static concrete owner type,
such as `Header::<dyn Fn() + 'static>::FLAGS`. Lifetime arguments
on functions and methods themselves (`f::<'a>()`), lifetime parameters of
associated constant owners, and lifetime arguments in patterns and function item
values are unsupported. Named lifetime arguments in constant-owned closures
are also unsupported.
Function-pointer casts retain named enclosing lifetimes through their input and
output rows, including casts inside function-owned closures.
Raw-pointer casts retain written nested reference lifetimes. A raw-to-raw cast
may change them, while a reference-to-raw conversion still owes its pointee's
outlives constraints, including when both erased pointer types are equal.
Elided output lifetimes on supported wrapped receivers, such as
`self: Pin<&mut Self>`, follow the receiver borrow.
Concrete qualified associated types in struct fields can normalize through a
selected impl while retaining their written input lifetimes. This covers owned
and borrowed `IntoIterator::IntoIter` fields, including nested fields. Selection
inputs remain invariant and contribute their well-formedness requirements even
when the selected output erases them. This mapping requires a fully resolved
output, represented header substitutions, and no additional lifetime-dependent
impl or trait prerequisites. Other selections retain explicit rejection.
In body annotations, a qualified projection may take another qualified
projection as a receiver or type argument. Each occurrence checks its own
inputs. A concrete output with no lifetime slots can forward through an
associated type definition once its impl header and the represented lifetimes
of its prerequisites have been checked.
Before relying on a normalized non-generic associated projection in a function
or method's ordinary trait bound, flux checks the selected impl's lifetime prerequisites
against the original declaration. This includes nested inputs, equality results
and type aliases. This declaration check does not turn quantified or callable
assumptions into global outlives requirements.
A type argument that is an associated output can use its declaration's static
or single lifetime outlives bound after proving the exact owning occurrence.
Independent output occurrences keep separate lifetime rows. Calls that need to
choose among multiple independent output bounds retain the conservative checks.
Projection normalization underneath an outer reference remains outside this
mapping because its additional output-outlives obligation must be proved first.
A trait's `impl` block may be for
some lifetimes only:
naming one twice (`impl<'a> PartialEq for Token<'a>`, whose `Rhs` is
`Token<'a>` too), naming `'static` (`impl Tr for &'static S`), or
bounding them (`impl<'a, 'b: 'a>`); a lifetime only its associated
types name is E0207, as in rustc.

Supertrait obligations are also checked at impl declarations, even for empty
or unused impls, under the lifetimes and bounds its header permits. A selected
supertrait impl may require only outlives relations that follow from that header.
Associated-type equalities on Self supertrait edges are proved against the
original header assumptions, comparing both types and represented lifetime
slots. Selected impl bounds also require matching projection types when no
lifetime slots are present. Nested selected projections that cannot be proved
from the header remain explicitly unsupported.
Associated-type definitions also check their declared bounds, including
associated-type equalities, under the impl header's universal lifetimes.
Projection selection on a definition's right-hand side must satisfy those
lifetimes even when its normalized result has no reference slots. Missing
projection input mappings remain explicitly unsupported.
Supertrait argument regions and higher-ranked callback input/output rows need
represented occurrence mappings. Missing mappings remain explicitly unsupported.

`Fn`, `FnMut` and `FnOnce` bounds may return references whose lifetime
is supplied by the callable contract. Owner-bearing function items passed to
contracts introducing higher-ranked reference inputs remain explicitly
unsupported; this conservative boundary can reject valid methods with
independent late input lifetimes. Fixed type-parameter or iterator-item inputs
do not introduce such binders.
For free function items, a signature lifetime fixed by an explicit bound or
trait predicate cannot become a fresh callback binder. Occurrences in associated
equalities and alias arguments count even when normalization erases them,
including tautological bounds. Type-only conditions such as `T: 'static` and
predicate-only lifetimes such as `'de` in `R: Read<'de>` do not bind a separate
slice loan `'s`. Their original obligations are still proved when the item is
used. Missing callback provenance is explicitly unsupported.
Unbounded named and elided free-function lifetimes remain supported.
Function-item-to-pointer coercions use the same provenance classification and
reject missing metadata. Predicate-bound lifetimes cannot be generalized by
first converting the item to a pointer, including through casts or `Clone`.
Immediate reification preserves named lifetimes in generic type arguments,
including arguments absent from the pointer's inputs and output. The original
function's bounds are checked against those rows. Inferred object bounds in
arguments such as `Box<dyn Error>` are checked too. Qualified promotions keep
these reification proofs before storing the function address. Standalone item
values and early-bound owner lifetimes remain guarded.

Callable bounds check their associated `Output` against the original input
lifetime rows. A fixed input lifetime or a lifetime captured by an instantiated
type argument cannot become a fresh binder. A function returning a static
reference therefore need not implement `for<'a> Fn(&'a T) -> &'a T`, even when an
explicit function-pointer coercion can shorten that return type.

Callable reference output lifetimes can be elided from a single input reference
(`F: Fn(&T) -> &U`). Each call's result borrows from its argument. This also applies to returned
opaque closures (`-> impl Fn(&u8) -> &u8`): the hidden closure must work
for every input lifetime, so a captured reference returned in this
example must be `'static`. A single-lifetime binder
expressing the same relationship (`for<'a> Fn(&'a T) -> &'a U`, also
in a `where for<'a>` clause) is supported. Other callable binder shapes remain
subject to the represented-region restrictions above.

Non-callable higher-ranked trait predicates are also supported in bounds,
supertraits and blanket implementations. Required predicates are proved for
fresh universal lifetimes; caller predicates retain correlations between repeated
and free lifetimes. Quantified subjects such as `for<'a> &'a T: Trait` keep
the same binder as the trait's arguments. Reference subjects and arguments,
including `for<'a> AddAssign<&'a X>`, are well formed inside that binder.
Those assumptions remain scoped to the bound and do not make T or X globally static. Associated equalities
in function, impl-header and trait-header bounds retain the original input
binder. For example, `for<'a> &'a R: IntoIterator<Item = <&'a L as IntoIterator>::Item>`
correlates both iterator items at the same borrow lifetime. Returned opaque
bounds such as `impl for<'a> View<'a, Item = &'a u32>` also retain that
relationship. An output lifetime must occur in the trait's inputs. Conflicting
input domains or output lifetime rows are rejected rather than selecting the
first erased-equal bound. Higher-ranked associated-family declaration bounds
remain subject to the represented-region restrictions above.

The borrow checker infers lifetimes as rustc's (non-lexical lifetimes,
with two-phase borrows for method receivers and borrows of distinct
fields), with its messages: a reference returned or stored must not
outlive what it borrows (E0597, E0515 for what a function returns,
E0716 for temporaries), a function's lifetimes must relate as its
signature and bounds say ("lifetime may not live long enough"), and a
trait's `impl` block's method may not ask more of its lifetimes than
the trait's ("`impl` item signature doesn't match `trait` item
signature"). As in rustc, a trait's `impl` block is chosen by types
alone, and then its header's lifetimes and bounds must hold for the
call's: `x == y` of an invariant type needs the same lifetime on both
sides, and `impl Tr for &'static S` a `'static` reference (E0597 for a
borrow of a local, E0521, "borrowed data escapes outside of function",
for a parameter's). So must what a callee's bounds say its associated
types are, and a type that is `Copy` for some lifetimes only where a
value of it is copied. A borrowed constant expression (`&5`, `&[1, 2]`) lives
forever, as rustc promotes it.
Const and static initializers also retain shared temporaries built by direct
const-function and const-method calls when their expression graph is immutable,
drop-free and contains no interior-mutable storage. Calls still execute during
constant evaluation, including their panics. This retention does not extend
runtime temporaries or temporaries inside const-function bodies.
Shared borrows of immutable, drop-free generic associated constants keep their
instance arguments until monomorphization. Qualified aggregates can also hold
generic function addresses with region-free arguments and no owner lifetimes.
Those addresses retain their function-pointer region checks before promotion.
Function type arguments carrying region slots remain outside this promotion path.

Shared borrows of temporary interior-mutable values cannot escape constant
evaluation, including through raw-pointer casts. Owned interior-mutable
constants and transient borrows remain accepted, as do empty arrays and absent
enum payloads. References to statics and their represented field, array-element
and subslice projections retain the original static address. Constant reads of
mutable static storage reject; static initializers may read initial values. Reinterpreted and
nested-dereference static address projections remain unsupported.

A literal empty mutable array (`&mut []`) can also be promoted, including
generic, dropping and aligned element types. Its empty storage is static;
lifetimes inside the element type remain constrained by their uses. Mutable
slice `Default` uses this construction without requiring `T: Default`.
Repeat arrays such as `&mut [0; 0]` remain unsupported for this promotion.
Nonempty mutable temporaries, other zero-sized values and named local storage
retain their ordinary borrowing restrictions.

Raw pointer methods and `core::ptr::read_unaligned` support exact sized
layouts through alignment-one reads. In constants, the evaluator reads the
value from its tracked allocation and checks the destination representation.
Callers must provide initialized, readable memory.

Slices and strings provide unsafe `get_unchecked` and `get_unchecked_mut`
through `SliceIndex`, including range indices. The caller must supply an
in-bounds index and, for strings, UTF-8 boundaries. String mutation preserves
UTF-8 through checked mutable ranges, while unsafe byte views require the
caller to restore that invariant before their borrow ends.

On x86-64, `core::arch::x86_64` and `std::arch::x86_64` provide
`__m128i`, `__m256i` and `__m512i` with native sizes and alignments. The bounded integer
API covers constructors, aligned/unaligned loads, 128-bit aligned/unaligned stores,
byte/halfword/word comparisons, byte masks, bitwise operations, wrapping adds,
halfword subtraction/multiplication, SSE unsigned high/widening multiplication,
logical immediate shifts, byte/word shuffles, byte alignment, halfword blending,
saturating signed packs, prefetch hints, and 128-bit half extraction/insertion.
Operations lower to Keel vector IR and
x86 intrinsics. Constructors and half composition use ordinary Rust.
Immediate ranges are checked after generic substitution, including function
values and legacy trailing constant arguments. This is not the full Rust
SSE/AVX API. The AVX-512 subset covers 64-byte unaligned loads/stores, XOR,
zero/eight-lane construction, low-128-bit casts and 128-bit quarter extraction.
Carryless multiplication supports 128-, 256- and 512-bit vectors, with independent
128-bit lanes and immediate bits 0 and 4 selecting the input halves.
SHA-256 message scheduling and two-round instructions are supported.
Floating-point vectors and other AVX-512 operations remain unsupported.
Vector arguments and returns through the C ABI are rejected.

x86 `target_feature` accepts `sse`, `sse2`, `sse3`, `ssse3`, `sse4.1`,
`sse4.2`, `avx`, `avx2`, `avx512f`, `pclmulqdq`, `vpclmulqdq`, `sha` and `xsave`. Feature implications permit safe calls between
annotated functions; memory operations retain their unsafe requirements.
Permissions reach Keel per function and are preserved by its optimizer.
The module-wide assembler permission union does not change baseline functions.
`is_x86_feature_detected!` works at the std root, in `std::arch` and through
imports. It supports the same feature names, checks CPUID and checks OSXSAVE
and XCR0 before reporting AVX/AVX2 or VPCLMULQDQ. AVX-512 detection also
requires OS-managed opmask and upper-ZMM state. `__cpuid`, `__cpuid_count`,
`_xgetbv` and `_XCR_XFEATURE_ENABLED_MASK` support dependency feature probes.
Unknown names are rejected.
Native Linux comparisons cover both optimization modes and match rustc.

On x86-64, `core::arch::asm!` supports Intel syntax with `in(reg)` and
`inout(reg)` operands, plus `lateout` outputs and split `inout`/`inlateout`
operands with `=>` when the input and output have the same type. Registers accept 16/32/64-bit integers, floats, thin pointers
and function pointers. Modifiers `l`, `x`, `e` and `r` select low-byte,
halfword, word and doubleword names. `nomem`, `readonly`, `preserves_flags`,
`nostack` and `pure` retain the existing bounded assembly interface.
`reg_byte` accepts 8-bit integers. `xmm_reg` accepts 32/64-bit integers,
floats and the embedded 128-bit x86 SIMD types; its optional `x` modifier
selects the XMM name. Discarded outputs and wider SIMD register
classes and the `att_syntax` option remain unsupported. The backend translates Rust register modifiers to
Keel's GNU operands and switches syntax for the template's Intel operand order.

On AArch64, `core::arch::aarch64` (also reexported as `std::arch::aarch64`)
provides distinct `uint8x16_t`,
`uint16x8_t`, `uint64x2_t`, `uint8x8_t` and `uint64x1_t` types, with their
Rust sizes/alignments and Copy/Clone/Debug. The bounded API includes
`vld1q_u8`, `vld1q_u8_x2` (returning `uint8x16x2_t`), `vdupq_n_u8`, `vceqq_u8`, `vandq_u8`, `vorrq_u8`,
`vreinterpretq_u16_u8`, `vreinterpretq_u64_u8`, `vreinterpret_u64_u8`,
`vgetq_lane_u64::<LANE>`, `vget_lane_u64::<LANE>`,
`vshrn_n_u16::<N>` and `vpmaxq_u8`. Calls require an unsafe context;
const lane indices and narrowing shifts (`1..=8`) are checked after substitution. Ordinary
wrappers support unsafe function pointers; closures calling them inside an
unsafe block can satisfy Fn bounds. Safe pointer conversions and direct
Fn-bound use of the target-feature items are rejected. On AArch64, explicit
unsafe functions with bodies, including const functions and methods, may carry
`#[target_feature(enable = "neon")]`, `crc`, `aes`, `sha2`, `sha3`, `dit` or `sb`.
Safe annotated functions, other features,
foreign declarations, required trait methods and `inline(always)` combinations
remain rejected. The attribute does not relax ordinary unsafe call rules.
Vector C ABI support remains unsupported. Narrowing currently lowers to scalar loads/shifts
and exactly eight byte stores. Pairwise maximum uses scalarized shuffles and
packed unsigned comparison/selection; native `shrn`/`umaxp` selection is not
implemented in the pinned Keel IR.
Additional floating-point, signed and polynomial vector types and byte-vector
tuple aggregates provide Copy/Clone storage with Rust sizes and alignments.
These storage types do not add vector operations or vector C ABI support.

`std::arch::is_aarch64_feature_detected!` accepts `"neon"`, `"crc"`, `"dit"` and `"sb"`,
querying the runtime CPU through macOS sysctl or Linux HWCAP. Imported aliases and explicit std in no_std crates
work. Other feature names remain explicitly unsupported. The macro is not
available directly under the std root, matching Rust's namespace.
Unsafe `__crc32b` and `__crc32d` provide reflected IEEE CRC folding with scalar
code; this adds no hardware CRC acceleration or backend instruction support.
Linux runtime detection is implemented but has not been executed natively.

The two lane-extraction wrappers and narrowing shift also accept rustc's
legacy trailing const argument in direct path calls, including aliases and
macro expansions. Literals and resolved constant paths are supported. In function
bodies, compound legacy arguments also use the ordinary constant checker and
evaluator, including arithmetic and const-function calls. Runtime values and
operations depending on generic parameters remain rejected. The trailing argument is
never evaluated at runtime. Explicit turbofish calls, parenthesized callees
and function values retain the modern signature and its safety rules.

Unions support signed/unsigned integers, floats, char, bool, tuples, function
pointers, thin raw pointers, fixed arrays, concrete Copy structs, enums and nested unions whose stored fields
recursively contain only those types, with default/`repr(C)`
layout, explicit alignment, Copy/Clone and whole-value moves. Fields share storage at offset
zero; size is the largest field size rounded to maximum alignment, and no
field niche is reused. Field reads/references require unsafe code, writes
require an initialized mutable union, and borrows of different fields overlap.
Copy/Clone copy storage without reading inactive fields or calling field Clone
implementations. A derived Eq checks each field's Eq bound at compile time.
Fields have no implicit destructors. Union type and const
parameters are supported. Copy is checked under the declaration's bounds.
`ManuallyDrop<T>` fields may hold non-Copy values without running destructors.
Construction relates the active field's lifetimes to the union's generic
arguments, including borrowed values passed as type parameters.
Thin raw pointers are storage boundaries; their pointees need not be Copy.
The pointee may retain lifetime arguments. Copy aggregates may carry lifetime
arguments and zero-sized PhantomData fields. Sized associated types get their
layout when the union is instantiated. Wide pointers, non-static stored-reference
field declarations, patterns, other derives and representation hints, and field
reinitialization after a move remain unsupported. Whole-value assignment can initialize or reinitialize a
union. Constants can construct and carry union values. Reads of another field
use the initialized field's storage and validate the destination type.
Field writes during constant evaluation remain unsupported. Type-only size and
alignment queries are supported.

Values are laid out in memory as rustc lays them out, so
`core::mem::{size_of, align_of, size_of_val, align_of_val}` (in the
prelude, as in rustc; `const fn`s, for sized types) give rustc's sizes:
struct and tuple fields reordered to leave little padding (in
declaration order with `#[repr(C)]`). `#[repr(align(N))]` on structs and
enums accepts unsuffixed power-of-two alignments through 2^29, preserving
aggregate size/stride and alignment in stack, static, argument/return and
heap storage. `repr(transparent)` preserves the layout and niche of its one
represented field. Additional fields must have size zero and alignment one
for every generic instantiation. Empty and entirely zero-sized wrappers are
also supported. `repr(packed)` and `repr(packed(N))` cap field and aggregate
alignment, including with `repr(C)`. By-value field access remains unaligned;
forming an insufficiently aligned reference is rejected, including implicit
borrows. Raw field addresses remain permitted. Owned fields are moved into
aligned storage for destruction. General SIMD representations remain unsupported.
Extra transparent fields must be provably zero-sized and alignment one from
their declaration. Unknown generic or associated fields and multi-variant enum
markers remain conservatively nontrivial, even when a particular instantiated
layout could be zero-sized.
The layout also keeps enums' tags as small as their
discriminants allow, and niches (`Option<&T>`, `Option<bool>`,
`Option<NonNull<T>>` take no more room than what they hold). `core::ptr`
has `null`, `null_mut`, `eq`, `read`, `write`, `copy`,
`copy_nonoverlapping`, `write_bytes`, `swap`, `replace`,
`drop_in_place` and `NonNull` (`new`, `new_unchecked`, `dangling`,
`as_ptr`, `as_ref`, `as_mut`, `cast`, `add`, `read`, `write`), including
metadata-preserving conversions from shared and mutable references to sized
or supported unsized targets. `NonNull<[T]>::len` reads only slice metadata;
`NonNull<[T; N]>` coerces to `NonNull<[T]>`, retaining the address and adding
length metadata. User wrappers with the same name gain no coercion support.
NonNull unsizing in constants remains unsupported. Raw
pointers have `is_null`, `cast`, `cast_mut`/`cast_const`, `addr`,
`add`, `sub`, `offset`, `wrapping_add`, `wrapping_sub`, `offset_from`, `align_offset`,
`read`, `write`, `replace`, `swap`, `drop_in_place`, `write_bytes`,
`copy_to`, `copy_from` (and their `_nonoverlapping` forms), `as_ref`
and `as_mut`; a `*mut T` coerces to a `*const T`. `align_offset` returns an
element count for sized pointees, with zero-sized and impossible-alignment
cases, and panics for non-power-of-two alignments. It is runtime-only and
does not establish allocation bounds or memory validity.
Volatile reads/writes preserve actual volatile operations for scalar values,
thin pointers and same-layout scalar wrappers. Aggregates with a supported layout
of at most 4096 bytes also work, including wide pointers,
enums and 128-bit integers. Aggregate accesses use multiple volatile integer
operations; they are not atomic. Larger layouts, including alignment padding beyond that limit, remain unsupported.
Unsafe `[T]::align_to<U>` splits a shared slice into a T prefix, aligned U
middle and T suffix, preserving whole-element boundaries and the source
lifetime. Zero-sized and impossible-alignment cases are supported. Callers
must establish the U values' validity; mutable and const forms remain absent.
Function-item and function-pointer casts to thin raw pointers expose the
reified function's address, including in static initializers. Runtime casts
to integers also expose that address. Both preserve the Rust/C ABI and
unsafe signature. Taking an
address grants no permission to invoke an unsafe or target-feature function.
Pointer-to-integer casts remain rejected in constants.
`core::mem::discriminant` returns a Copy/Clone, Eq, Hash and Debug variant identity
without inspecting or moving its payload. Constant evaluation is supported for
represented enum values. `mem::transmute_copy` checks the destination size and
copies bytes into correctly aligned storage at runtime; its unsafe contract
requires the copied value to be valid and ownership to be respected.
`core::mem` has
`forget`, `ManuallyDrop` (with `Deref` and `Clone` when its payload is `Clone`) and `MaybeUninit` (`new`,
`uninit`, `zeroed`, `write`, `as_ptr`, `as_mut_ptr`, `assume_init` and
its `_read`, `_ref`, `_mut` and `_drop` forms). Const `MaybeUninit::uninit`
creates storage without an initialized payload, including in arrays and nested
static cells. Metadata preserves this state; emitted storage may use zero bytes
without treating them as an initialized `T`. Extracting or reinterpreting an
uninitialized payload during constant evaluation is rejected, except inhabited
zero-sized payloads, which require no initialized bytes. Const
`MaybeUninit::zeroed` fills the storage with zeros and checks validity when a
typed read interprets the payload. Const `write` and
`as_mut_ptr`, plus raw-pointer `read` and `write`, operate on live local storage.
Const callees and pointer aliases observe the same allocation. Typed writes and
byte copies may initialize parts of an allocation in any order. Unwritten bytes
remain uninitialized when a `MaybeUninit` value is exported in metadata. Byte
copies through `MaybeUninit` preserve pointer provenance, including when copies
reassemble the pointer from individual bytes.
`assume_init` requires every nonzero-sized payload field to be initialized.
Writes check allocation lifetime, bounds, alignment and mutable provenance.
Shared reborrows conservatively freeze that allocation against further writes,
even after the shared borrow's last use. Pointers into expired local storage
are rejected. Raw pointer `add`, `sub` and
`offset`, plus `NonNull::add`, support constant evaluation for represented
allocations. Offsets preserve the original allocation and static relocation,
including through promoted subslices. Nonzero byte displacements must fit
`isize` and stay in bounds or at the one-past address. One-past pointers can
move back into bounds, but cannot be read or turned into nonempty references.
Zero displacements, including arbitrary counts on zero-sized pointees, preserve
unbacked raw addresses. Wrapping offsets preserve the original allocation even
outside its bounds. `offset_from` can compute the distance within one allocation.
Thin integer-to-pointer casts preserve thin raw addresses in constants. These
addresses grant no reference validity: dereferencing these unbacked addresses,
constant pointer comparisons,
pointer-to-integer casts, and wide-address casts remain rejected.
Constant pointer reinterpretation supports initialized scalar, fixed-array
and concrete struct views with checked bounds, alignment and scalar validity.
Pointer casts retain the original allocation layout and address, including
slice metadata when represented. Read-only local storage is tracked for its
frame lifetime; a reference into expired storage cannot escape. Copying a
reference stored in a temporary Cell preserves the original referent. Padding
reads, symbolic address bits, unrepresented
projected reborrows, general unsizing views and nonempty Box ownership remain
unsupported. Owned UnsafeCell borrowing and general const allocation are not
provided. Evaluation limits also bound aggregate view construction.
`Vec::new` and `NonNull::dangling` are const constructors, preserving element
alignment without allocating. Constructing a null `NonNull` in a constant is
rejected.

At run time flux matches rustc with `-C overflow-checks=off -C
panic=abort`: arithmetic wraps, shift amounts are masked to the type's
width, and division by zero or `MIN / -1` panics. Programs print with
`println!` and its relatives and call C through `unsafe extern "C"`
blocks.

`fluxc miri file.rs -- args` interprets a single program's MIR and checks
memory operations at their source locations. It emulates supported foreign
calls for I/O, allocation, arguments, environment and process exit. It runs
one thread and supports single-threaded atomic operations. Threading, inline
assembly and dynamic borrow checking are outside its current coverage.
An ordinary panic can produce a diagnostic and exit with status 1, which
the interpreter also uses for undefined behavior.

`core::any::type_name` and its `std` reexport return static diagnostic type
descriptions after generic substitution. Formatting is implementation-specific;
Flux's diagnostic printer can omit module paths and names are not unique.
The function is non-const. `TypeId::of` supplies opaque graph-local structural
identities, shared by constant evaluation and generated code. `Any` supports
checked shared/mutable downcasts, including represented Send/Sync marker bounds.
`Arc<dyn Any + Send + Sync>::downcast` retains the allocation and reference counts.
TypeId bits and ordering do not promise rustc's external ABI.

The embedded `std` facade allows paths such as `std::fmt`,
`std::mem`, `std::ops::Index` and `std::vec::Vec` to name the original
`core`/`alloc` definitions. `thread::panicking()` returns false because Flux
aborts without unwinding. Native `thread_local!` storage supports `LocalKey`
access and thread-exit destruction through POSIX TLS. A final declaration may
omit its semicolon. RefCell keys provide
`with_borrow` and `with_borrow_mut`; their callback borrows cannot escape. Qualified and imported
macro calls work, including explicit std imports in no_std crates. Callback
borrows cannot escape, and destroyed keys reject access. Scoped native threads
support borrowed closures through `thread::scope`, `Scope::spawn` and consuming
join handles. Scope exit joins dropped handles and nested workers; worker panics
abort. Unscoped Rust thread creation and an unwinding runtime remain unsupported.
`OsStr` and `Path` are genuine unsized Unix-byte wrappers, and PathBuf owns its
bytes. Paths compare, hash and strip prefixes by normalized components, while
filesystem calls preserve original spelling. `fs::read`, `read_to_string` and
`canonicalize`, plus `Path::is_file`, call the native Unix runtime. NUL paths
reject; non-Unicode paths remain representable. Windows paths, general file
handles, writing and directory iteration remain unsupported.
`env::current_dir()` obtains the native Unix current directory, preserves path
bytes, retries with a larger buffer on ERANGE, and returns OS failures.
`env::consts::{OS, FAMILY, ARCH}` describes the fixed target. `env::var` accepts
`AsRef<OsStr>` keys and returns UTF-8 values or VarError, preserving non-Unicode
Unix bytes in an owned OsString. NUL or `=` in keys reports NotPresent.
Unsafe `env::set_var` and `remove_var` use Unix `setenv` and `unsetenv`.
Callers must exclude concurrent environment access, as their safety contracts require. Sized `Rc<T>` supports shared
ownership, clone-on-write and unique extraction, and remains neither Send nor
Sync. `Rc::downgrade` and `rc::Weak` keep allocation storage alive independently
of the payload. `make_mut` detaches outstanding weak handles without cloning a
solely owned payload. Weak unsizing and cyclic construction remain unsupported. Atomics and
synchronization follow the bounded APIs described above.

## Deliberately rejected

- **Reserved keywords.** In edition 2024, `gen` and `try` are reserved, so
  `rng.gen()` and `try!(...)` are errors. Edition-aware source graphs retain
  the keyword rules of their declared edition.
- **Struct literals in conditions** (`if x == S { a: 1 } {}`): rejected as
  in rustc; parenthesize them. As in rustc, one whose `{` is followed by
  `name:` is reported once and read as a struct literal.
- **Comparing a cast with `<`** (`x as usize < y`): the `<` starts generic
  arguments, as in rustc. `<=` and other operators work.

## Not supported yet

- `auto trait` and specialization (`default fn`).
- Items, types, patterns or expressions nested more than about 2,000 levels
  deep.
- Negative impls (`impl !Send for T`), `yield` and `gen`
  blocks, `try` blocks.
- Cargo single-file package execution. The source parser preserves shebang
  lines and frontmatter as trivia.
- Validation that rustc does after parsing: escape sequences in literals
  outside bodies (lowering checks those in bodies and constants),
  suffixes, attribute placement, `let` outside conditions.


Procedural macros supplied by the Cargo-backed driver support function-like,
attribute and derive expansion, including imported aliases and declared derive
helpers. Export names and kinds come from the compiled host catalog, so
macro-generated exports are supported even without literal source declarations.
Derive helpers are recovered only from checked explicit declarations. When helper
metadata is unavailable, ambiguous bare attributes on the item or its fields
are rejected before attribute macros execute. This includes builtin attributes
such as `repr`, which can collide with derive helpers. Helper-bearing generated
derives are not yet supported; cfg, derive and qualified attributes retain their
ordinary handling. The driver uses rustc-built host dylibs through a matching out-of-process
toolchain server; the expanded target code still passes Flux's ordinary checks.
Direct file builds do not discover host artifacts. Input spans retain macro_rules hygiene contexts. Unsupported definition-site
output hygiene and token representations produce diagnostics rather than silently
changing expansion semantics. See the [driver contract](../crates/flux-cli/README.md#cargo-backed-source-builds)
for the exact toolchain and host-process restrictions.

The standalone package driver also supplies local hosts through this same
interface. `--macro-host-compiler flux` compiles dependency-free macro hosts
and their replacement token runtime with Flux. Cargo-built macros retain
their compiled catalogs and toolchain server. See
[local host limits](PACKAGE_DRIVER.md#local-procedural-macro-hosts).


### Backend library API additions

Raw pointers provide runtime `wrapping_offset`. Arrays implement `Borrow<[T]>`
and `BorrowMut<[T]>`, generic Index/IndexMut, and shared/mutable slice-to-array
reference TryFrom conversions without a Copy bound. Slice `as_chunks` and `as_chunks_mut` return fixed-array
chunks and a remaining suffix. `as_rchunks` returns a remaining prefix followed
by fixed-array chunks. These APIs reject zero chunk sizes. Constant raw slice
construction accepts represented, correctly typed array/slice storage; it does
not manufacture valid references from integer addresses. Offset slices retain
their original allocation and element-count metadata.

All twelve signed and unsigned `NonZero` integer wrappers provide checked and
unchecked construction, value access, formatting and integer conversions. Their
layouts reserve zero as a niche, and constant construction validates that range.
`From` supplies Rust's 35 lossless widening conversions between nonzero integer
types, including unsigned-to-larger-signed conversions.
Float primitives provide const `copysign` and `recip`. `String::new` is const;
`FromUtf8Error` implements Display and Error; Box implements AsRef/AsMut; Arc
accepts owned boxes of sized values, slices and str. Fuse implements Debug, and
VecDeque supports initial capacity and range draining. Drain iterators borrow
the deque exclusively, yield removed elements from either end with an exact
remaining length, and drop unconsumed elements before restoring the retained
tail. Wrapped storage and zero-sized elements preserve their ownership counts.

Ordered maps provide retain, borrowed-key ranges, into_values, last_key_value and
clear. Ordered sets provide retain, remove, pop_first and clear. Unix paths
provide file_name, with_file_name and with_extension using their byte component
semantics. These APIs retain their allocation, ownership and panic contracts.

### Current-pin self-hosting prerequisites

`offset_of!(Type, field.path)` supports sized structs, tuples and unions, including
packed fields, raw identifiers and generic containers. It checks field privacy and
uses the instantiated layout in constant evaluation and code generation. Traversing
references or dereferencing pointers in a field path remains unsupported, as in Rust.
Offsets in unsized containers remain unsupported.

Argument-position `impl Trait + ?Sized` preserves the anonymous parameter's relaxed
bound. Associated outputs may declare `?Sized`, including generic associated types.
Outputs without that declaration must be Sized. Return-position `impl Trait + ?Sized`
remains unsupported.

The Unix library supplies `fs::read_dir`, owned directory entries, `symlink_metadata`,
file-type queries, Unix symlink creation and device/inode/change-time metadata queries.
`fs::DirBuilder` controls recursive creation; Unix `DirBuilderExt::mode` sets
permission bits filtered by the process umask for each newly created directory.
Both Darwin and Linux supply recursive directory removal without traversing
child symlinks. Linux pins directories with file descriptors, opens children
relative to their parents with `O_NOFOLLOW`, and deletes entries with `unlinkat`.
A root symlink with a trailing slash is rejected before traversal. This differs
from the tested Linux Rust runtime, which can empty that target before returning
`NotADirectory`. Ordinary root symlinks are removed without changing their targets.
`env::current_exe` returns a canonical executable path. `thread::sleep` resumes after
signal interruption. Native tests compare directory operations, stat record fields,
executable discovery and sleeping with rustc on arm64 macOS. Focused x86-64
Linux comparisons cover file I/O, clocks and recursive removal, including
non-Unicode names, read-only files, descriptor cleanup and symlink replacement races.
`env::args_os` copies raw argument bytes on both hosts. Linux's generated C entry
point hands argc/argv to the core runtime before invoking user main or its
termination runner. Each iterator owns a snapshot, including empty and
non-Unicode arguments; it remains neither Send nor Sync.

The bounded `process::Command` interface supports spawning, inherited/explicit
environments, working directories, owned stdio pipes, simultaneous stdout/stderr
capture, exit status and Unix signals on arm64 macOS and glibc x86-64 Linux.
Child pipe handles can borrow their file descriptor, transfer it as a raw
descriptor, and convert to and from `OwnedFd`.
Linux reports ENOEXEC for executable files without a shebang; Darwin supports
its shell fallback. Pipe writes preserve the parent's SIGPIPE policy and children
restore SIGPIPE's default disposition. Channels support unbounded, bounded and
rendezvous sends, disconnects and monotonic receive timeouts on both hosts.
Linux uses the installed glibc pthread ABI and requires glibc 2.30 or newer.

Unsigned AArch64 NEON lane duplication, greater-than/equality masks, bitwise AND,
wrapping subtraction and wrapping horizontal sums support u16x8, u32x4 and u64x2.
Halfword loads accept unaligned addresses. These implementations use scalar lane
operations and do not establish hardware acceleration. `hint::select_unpredictable`
selects and drops values normally without an optimizer hint.

Core `Pin` supports unsizing its trusted Box, reference, Arc and Rc pointers
to slices and trait objects, including object upcasts. The coercion preserves
the payload's address, ownership, and represented lifetime constraints.
`Box::pin(value)` infers the concrete payload before converting to a pinned
slice or object. Borrowed associated outputs on generic non-callable objects
retain their independent equality rows. Safe `Pin::new` still requires Unpin.
Custom pointer coercions and nested Pin coercions remain unsupported.

The embedded `future`, `pin` and `task` modules support manually polled futures,
Pin receivers, pinned references and Option projections, Poll, Context and raw
waker callbacks. References to `RawWakerVTable::new(...)` with constant function
callbacks can be promoted to static storage, including generic callback instances. `Pin::as_deref_mut` reborrows a nested pinned pointer without
requiring its target to be Unpin. `pin!` moves a value into temporary storage and extends that
storage through its enclosing initializer where Rust does. Safe mutable access
requires Unpin. Replacing a pinned value drops the old value in place.

Async blocks and async move blocks produce futures with stable heap storage.
Await accepts Future values, preserves live locals, and resumes at the suspended
await after Pending. Cancellation follows the saved scope-cleanup path, including
partially moved values and conditional drop flags. Nested futures and borrowed
outputs retain their capture and output region constraints. Send and Sync are
proved from captures and initialized state retained across suspension. The
output type alone does not determine those markers or require the future to
borrow its output's lifetime. Futures remain !Unpin. Each lifetime in a saved
type may be any, as in rustc, so `unsafe impl<T> Send for W<T, T>` doesn't cover
a saved `W<&'a u8, &'b u8>`. A type behind `impl Trait` is checked without its
lifetimes, so flux also rejects a returned `W<&'a u8, &'a u8>` where a caller
needs `Send`, and rustc accepts it. Async functions, including generic
functions, inherent methods and trait methods, return an opaque Future whose
Output is the written return type. Calls move every argument into the future;
parameter patterns and the body run when it is polled. Unused arguments remain
owned until completion or cancellation. Input lifetimes are captured in every
supported edition, including edition 2018. Inline recursive future storage is
rejected; boxed recursion is supported. Async closures and custom IntoFuture
conversions remain unsupported.

AArch64 assembly accepts input-only `in(reg)` and `in(vreg)` operands alongside
tied `inout` operands. Inputs may be expressions and are evaluated once in source
order without writeback. Scalar and vector transports preserve their bits; pure
assembly still requires an output. Separate `out` and `lateout` operands use the same output transport.
Discarded output operands (`out(reg) _`, `inout(reg) value => _`) reserve
the declared register without writing an output place. Split inputs are evaluated
once. Pure assembly requires at least one output that is not discarded.
Assembly templates can come from macros that expand to string literals.
On Darwin, direct assembly supports forward and backward numeric label
references. The assembler already enables LSE, so `.arch_extension lse`
is accepted.


Explicit register operands support `in`, `out`, `lateout`, `inout`, and
`inlateout`. AArch64 accepts x0–x8, x16–x17, v0–v7, and v16–v18,
including their width aliases. The x86-64 subset is rax, rcx, rdx, rsi, rdi,
r8–r11, xmm0–xmm15, and their integer width aliases. These are bounded by
the pinned backend's register pools. Explicit operands cannot be named or
referenced by template placeholders. Overlapping explicit operands, including
width aliases of one register, remain unsupported; use one tied operand.
Discarded outputs and other registers remain unsupported.

Slice first/last array windows check bounds, including empty and zero-sized
windows. Array owning iterators expose only their remaining initialized elements
through `as_mut_slice`. Raw and NonNull byte offsets support unsized pointees and preserve slice length
or vtable metadata. Element offsets and unsigned forward distances require sized
pointees. Byte add/sub also work in constants with allocation-bound checks;
nonzero offsets of custom DST tails in constants remain unsupported. Address
mapping preserves wide-pointer metadata.
Raw pointer equality and `ptr::eq` compare the data address and metadata without
reading the pointee; wide-pointer ordering remains unsupported. `ManuallyDrop`
accepts unsized payloads, and `needs_drop` handles slices and erased objects.
Nonzero integers support bitwise OR with the underlying integer and each other.

Uniformly quantified lifetime parameters in explicit auto-trait impls may occur
inside type arguments. Static specialization, repeated lifetime parameters and
region-dependent bounds remain outside this admission profile. Nested function
pointer signatures may capture generic types; nested free lifetimes and function
item reification with region-bearing type arguments remain unsupported.


Generic lifetime trait methods may be unsafe and may put ordinary bounds on
owner type parameters. Anonymous argument `impl Trait` parameters and Fn-family
callback bounds retain their inferred parameter and binder tables.
Type-parameter outlives bounds such as `K: 'a` retain the owner's stored requirements in the method contract. Admission reconstructs the
written owner bounds and rejects missing or changed metadata. Named lifetime
relations and type-outlives subjects that need projection region tables remain
outside this profile.


Impl-method `Self` outlives conditions use the impl header's concrete type and
lifetime rows. Omitted object lifetimes in body annotations and call type
arguments are inferred; declaration aliases and defaults keep their declaration
lifetimes. Explicit static bounds and static supertraits remain enforced.
Opaque return outlives checks materialize stored associated fields with their
selected output rows, including flattened borrowed iterators.


A direct object type argument inherits an explicit lifetime bound from its
containing type's parameter, including through a type alias. Body inference does
not erase that default. Multiple containing bounds may be inferred in bodies;
ambiguous defaults in declarations reject. An elided containing lifetime whose
shared default row cannot be represented reports an unsupported diagnostic;
write the object lifetime explicitly in that case.

Shared borrows of immutable statics may appear inside promoted arrays and enum
values, including cyclic static graphs. The promoted reference retains the
static allocation's address. Non-generic free functions and defined statics
accept `no_mangle`. Defined functions without type or const parameters and
defined statics accept `export_name`. Edition 2024 requires the `unsafe(...)`
spelling for both attributes. The compiler retains these definitions when
only native code references their symbols.

Inline assembly also accepts tied `inlateout` operands, `lateout` places and
integer `const` operands written as literals, constant paths, const parameters,
or closed inline const blocks. Late outputs use conservatively tied registers
seeded without reading the output place. Function-pointer late outputs, separate
input/output expressions and general const expressions remain unsupported.
AArch64 DIT register access, immediate enable/disable and the SB instruction are
encoded after register allocation for the pinned assembler.

`core::alloc::GlobalAlloc`, reexported through `alloc::alloc` and `std::alloc`,
provides allocation/deallocation contracts and default zeroing/reallocation.
A failed default reallocation preserves the old block. This does not add
custom global allocator registration.

The bounded AArch64 NEON API includes word/halfword/byte shifts and extraction,
byte arithmetic, saturation, comparison and selection masks, byte maximum
reduction, word/halfword bitwise operations, reversal and reinterpretations used
by aho-corasick, chacha20, base64 and httparse. Immediate ranges are checked on collected instances,
including reified function pointers. Scalar implementations preserve lane
results and do not establish hardware acceleration. The AArch64 floating-point
NEON operations used by Glam include native vector arithmetic, comparisons,
rounding, reductions, shuffles, and fused multiply-add.
The CRC and Adler-32 routines used by crc32fast and zlib-rs can use AArch64
polynomial multiplication, CRC instructions, and NEON widening and lane
operations. On Darwin and Linux, the `aes` runtime feature probe requires both
AES and PMULL support.

Modern futures-util 0.3.34 builds from unchanged registry sources with its
default features and with `io`, `sink` and `channel` enabled. The maintained
`futures_util_readiness` test compares native consumer output with rustc in
Flux debug and release builds. It exercises higher-ranked callback adapters,
try-future chains, streams, buffered futures, peeking, sinks, remote handles
and asynchronous I/O. The same consumer runs with both rustc-hosted and Flux-built procedural macros.
Flux-built macro output accepts anonymous lifetimes such as `'_`.
Futures 0.1 compatibility and portable-atomic dependencies are not covered by
this support milestone.

Derives preserve inline and projected generic bounds through macro expansion.
Impl self types can use associated outputs inherited through local or imported
supertraits. A selected inherited definition with a closed, region-free output
can be used when trait arguments contain references. Its impl requirements still
receive a separate lifetime proof. Region-dependent inherited outputs retain
their existing occurrence-table boundaries.

Higher-ranked callback proofs retain ordinary caller bounds and check a selected
closure's exported requirements. Auto-trait projection bounds may rely on the
well-formedness conditions already implied by their self type. Pinned receivers
whose Self is a mutable reference keep their wrapper when passed by value.
Borrows through raw pointer dereferences retain region constraints without
claiming exclusive access to that pointee's allocation.

Rayon 1.12.0 and rayon-core 1.13.0 build from unchanged registry sources on
AArch64 macOS. The `rayon_readiness` test compares native output with rustc in
Flux debug, fast-build and release modes. It covers parallel collection and drain
adapters, borrowed multizip, cloned captures, mutable slices, sorting, string
iteration, custom pools, scoped jobs and `join`. This is consumer coverage, not
an execution of Rayon's complete upstream test suite.

Associated output bounds such as `Iterator<Item: Send>` elaborate into predicates
on the named owner's output, including inherited outputs and nested bounds.
Associated family constraints, higher-ranked output constraints and empty
`Item:` constraints remain explicitly unsupported.

Collection conversions include boxed slices into vectors, heap into vector,
and vector/deque ownership transfers. A contiguous vector keeps its allocation
when converted to a deque. Deques preserve capacity while moving wrapped spans
into vector order. Mutable slices support reverse chunks, inclusive splitting
and adjacent-group splitting with double-ended iteration.

### Nightly syntax parsing

The parser preserves specialization's `default fn` and `default impl`, including
in inactive modules. HIR lowering reports active specialization as unsupported.
`default` remains an identifier outside its qualifier position. The parser
preserves the syntax of removed `box` patterns and reports them as errors.


## Selected registry compatibility

The selected default-feature library graphs for itertools 0.15.0, URL 2.5.8,
tracing-subscriber 0.3.23, proc-macro2 1.0.107, quote 1.0.47 and syn 3.0.10
have native consumer comparisons on arm64 macOS. The consumers compare debug,
fast-build and release output with Rustc. Procedural-macro hosts use Rustc;
the target libraries and consumers compile with Flux. These checks retain
upstream sources and default features and do not qualify every upstream test.

The target `proc_macro` crate models use outside a macro invocation: empty
streams support ordinary collection and formatting operations, and
`is_available()` is false. Invocation-only operations panic outside a host.
Flux's procedural-macro invocation host remains separate.

Closed inline constants have independent evaluation frames and static storage.
Generic inline constants wait for instantiation. Constant pointer views retain
allocation, bounds, alignment and value-validity checks. Transparent slice
wrappers may include zero-sized marker fields. Byte-backed union slice views
retain initialized byte storage without requiring every overlapping field to be
valid. Direct reads of an overlapping field use the same initialized-storage
and value-validity checks.

Free functions may receive explicit lifetime arguments when every named lifetime
has an explicit outlives bound and the signature introduces no additional elided
lifetimes. Other explicit function lifetime forms retain an unsupported diagnostic.

The 2026-11-12 corpus follow-up adds primitive float `to_int_unchecked` for
integer destinations, inherited associated bindings with explicit Self and
forwarded generic arguments, and occurrence-matched quantified header equalities
with region-free output types. Ordinary qualified projections retain lifetime
rows from reference type arguments. `dyn Error` provides type tests and borrowed
downcasts using an unforgeable library type identity method.
PathBuf supports const empty construction, fallible reservation, exact
reservation, shrink-to, leaking and appending extensions. Mutable Path and
OsString views preserve Unix bytes. `path::absolute` normalizes separators and
current-directory components without resolving symlinks or parent components.

`char::UNICODE_VERSION` exposes the same version as `core::char::UNICODE_VERSION`
and the compiler's Unicode tables. `u8::escape_ascii` returns the existing
ASCII escape iterator, including double-ended iteration and display.

The corpus API pass adds `Vec: AsMut<[T]>`, vector drain debug formatting,
`VecDeque::{retain, retain_mut, swap}`, `HashMap::try_reserve`, borrowed HashSet
union/intersection/difference/symmetric-difference operators, and RefCell
ordering. Deque retention preserves unvisited values if a predicate unwinds.
`Ref` and `RefMut` implement Display through their guarded values.
`Iterator::{is_sorted, is_sorted_by, is_sorted_by_key}` stop at the first
violating pair, and unordered comparisons return false.
Generic `NonZero<T>` supports the primitive integer types; the named integer
wrappers are aliases. Constants reject zero payloads and Option preserves the
integer-sized niche. Integer unchecked arithmetic and shifts, `assert_unchecked`,
and const Option unwrapping retain their unsafe preconditions.
Duration provides subsecond microsecond and millisecond queries.
`TcpStream`, `TcpListener` and `UdpSocket` support owned/borrowed Unix descriptor
interoperation and duplication. Connection, binding and stream I/O through these
standard types remain unsupported. Socket libraries can transfer descriptors
without transferring or closing them twice. Unix socket addresses support
pathname construction, validation, pathname queries and unnamed addresses.
`ptr::copy`, `ptr::copy_nonoverlapping`, and raw-pointer `copy_to`/`copy_from`
methods (including their nonoverlapping forms) are const. Constant evaluation
checks bounds, alignment, destination mutability and nonoverlap. Typed copies
preserve symbolic pointers, uninitialized slots and aggregate storage; overlapping
copies snapshot their source before writing. Copies through byte views support
represented integer bytes and fields. Partial writes into uninitialized scalar
storage, partial pointer representations, byte reads across padding, and proving
nonoverlap between a projected local snapshot and its root allocation remain
unsupported. Runtime copies lower to memory-copy operations.

Hash-map entry views retain table storage and counters independently of the
hasher type, matching the public Entry, OccupiedEntry and VacantEntry arities.
Entries and map iterators provide standard debug formatting.

Float literals can call in-scope trait methods before their concrete type is
known. Trait obligations and later constraints can select `f32` or `f64` before
numeric defaults apply. Type-level constant evaluation retries layout-dependent
calls after independent constants resolve the field types they need.

Type-position macro expansions retain anonymous constants, including const generic
arguments in qualified trait calls and constants inside nested type macros.
Boxed strings convert into boxed bytes without reallocating. Generic Box<T> to
Rc<T> conversion supports unsized payloads and retains their metadata without
cloning the value. Error objects with Send or Send + Sync support borrowed and
owned downcasts. Pointer addr_eq compares data addresses without metadata.
Core and std share IP and socket-address types through core::net. Parsing and
formatting those values do not allocate; name resolution and socket ownership
remain in std::net.
