# Flux

Flux is an experimental Rust compiler and package manager. It builds native
executables with Keel and ships its own
`core`, `alloc`, and `std`. The project aims to match rustc's behavior and
build existing Cargo projects. [Keel backend](https://github.com/hxyulin/keel)

`fluxc` compiles individual Rust files and can print their tokens, syntax
trees, HIR, and MIR. `flux` works with Cargo manifests and lockfiles. It can
resolve and fetch dependencies, check and build workspaces, run binaries and
tests, and compile build scripts and procedural macro hosts.

## Quickstart

Build both binaries with stable Rust. Native executables are supported on
arm64 macOS and x86-64 Linux. On Linux, Flux uses a glibc C toolchain to locate
startup objects and system libraries.

```sh
git clone https://github.com/hxyulin/flux-lang.git
cd flux-lang
cargo build -p flux-cli --bins
target/debug/fluxc run examples/hello.rs
```

Use `flux` with an existing Cargo project. Keep the two binaries together so
`flux` can find its sibling `fluxc`. If the project has no `Cargo.lock`, run
`flux generate-lockfile` with the same manifest path first.

```sh
target/debug/flux check --manifest-path path/to/Cargo.toml
target/debug/flux build --manifest-path path/to/Cargo.toml
target/debug/flux run --manifest-path path/to/Cargo.toml
```

Package selection, offline builds, and optimization modes are covered in the
[CLI reference](crates/flux-cli/README.md).

## Compatibility

On December 18, 2026, the complete maintained regression suite on arm64
macOS passed **643 of 643 test targets (100%)**. It includes native
compile-and-run comparisons with rustc and **48 of 48 passing registry
consumer tests**. Those consumers exercise pinned crate versions and selected
features in debug, fast-build, and release modes.
[Runtime suite](tests/run) · [Registry consumers](crates/flux-cli/tests/corpus_crates.rs)

In a separate edition-aware parser census on November 11, 2026, Flux parsed
**68,253 of 68,253 files (100%)** after excluding 42 files that rustc also
rejected in parse-only mode. That census measured syntax coverage. The
surveys can also measure build coverage over a local registry cache.
[Crate graph surveys](tests/corpus/README.md) · [Language and library limits](docs/LANGUAGE.md)

Flux has also built itself on arm64 macOS and x86-64 Linux. In the recorded
bootstrap on each host, the first Flux-built compiler and the compiler it
produced were byte-for-byte identical.
[Self-hosting guide](docs/SELF_HOSTING.md)

## Development

Run `just test-fast` for smoke tests or `just check` for full validation.
When reporting a compiler discrepancy, include a small program and the results
from both Flux and rustc. [Contributor guide](CONTRIBUTING.md)

- [Architecture](docs/ARCHITECTURE.md)
- [Documentation index](docs/README.md)

## License

Flux is available under the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.
