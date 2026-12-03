//! The normal driver consumes checked dependencies after their sources are removed.
mod flib_support;

use std::process::Command;

#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use scratch::Scratch;

fn scratch() -> Scratch {
    Scratch::new(std::env::temp_dir().join("flux-flib-tests"))
}
impl Scratch {
    fn command(&self, args: &[&str]) {
        let output = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(self.path())
                .args(args),
            "driver",
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn imported_family_equality_keeps_the_written_lifetime() {
    let s = scratch();
    let root = s.path();
    std::fs::write(
        root.join("family.rs"),
        "pub trait Family { type Item<'a>; }\n\
         pub fn get<'a, T: Family<Item<'a> = &'a u32>>(value: T::Item<'a>) -> &'a u32 { value }",
    )
    .unwrap();
    s.command(&[
        "build",
        "family.rs",
        "--crate-type=lib",
        "-o",
        "family.flib",
    ]);
    std::fs::remove_file(root.join("family.rs")).unwrap();

    std::fs::write(
        root.join("main.rs"),
        "struct Borrow; impl family::Family for Borrow { type Item<'a> = &'a u32; }\n\
         fn main() { let value = 42; println!(\"{}\", family::get::<Borrow>(&value)); }",
    )
    .unwrap();
    s.command(&[
        "build",
        "main.rs",
        "--extern",
        "family=family.flib",
        "-o",
        "program",
    ]);
    let output = flib_support::run(&mut Command::new(root.join("program")), "family-run");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"42\n");

    std::fs::write(
        root.join("rejected.rs"),
        "struct Static; impl family::Family for Static { type Item<'a> = &'static u32; }\n\
         pub fn get(value: &u32) -> &u32 { family::get::<Static>(value) }",
    )
    .unwrap();
    let output = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .current_dir(root)
            .args([
                "build",
                "rejected.rs",
                "--crate-type=lib",
                "--metadata-only",
                "--extern",
                "family=family.flib",
            ]),
        "family-rejected",
    );
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && errors.contains("borrowed data escapes"),
        "{errors}"
    );
}

#[test]
fn imported_enum_constant_promotion_matches_rustc() {
    let s = scratch();
    let root = s.path();
    std::fs::write(
        root.join("values.rs"),
        r#"
pub struct DropField;
impl Drop for DropField { fn drop(&mut self) {} }
enum Tag { Literal = 10 }
pub enum Text { Literal(u8, &'static str), Owned(String), Drop(DropField) }
impl Text {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Literal(tag, text) if *tag == Tag::Literal as u8 => text,
            Self::Owned(text) => text,
            _ => "other",
        }
    }
}
const fn make_text() -> Text { Text::Literal(Tag::Literal as u8, "call") }
pub const DIRECT: Text = Text::Literal(Tag::Literal as u8, "literal");
pub const ALIAS: Text = DIRECT;
pub const CALL: Text = make_text();
pub const HAS_DROP: Text = Text::Drop(DropField);
"#,
    )
    .unwrap();
    let rustc_dep = flib_support::run(
        Command::new("rustc").current_dir(root).args([
            "--edition=2024",
            "--crate-type=rlib",
            "values.rs",
        ]),
        "promotion-rustc-dependency",
    );
    assert!(
        rustc_dep.status.success(),
        "{}",
        String::from_utf8_lossy(&rustc_dep.stderr)
    );
    s.command(&[
        "build",
        "values.rs",
        "--crate-type=lib",
        "-o",
        "values.flib",
    ]);
    std::fs::remove_file(root.join("values.rs")).unwrap();

    std::fs::write(
        root.join("main.rs"),
        "fn direct() -> &'static str { values::DIRECT.as_str() }\n\
         fn alias() -> &'static values::Text { &values::ALIAS }\n\
         fn main() { println!(\"{} {}\", direct(), alias().as_str()); }",
    )
    .unwrap();
    let rustc_program = flib_support::run(
        Command::new("rustc").current_dir(root).args([
            "--edition=2024",
            "main.rs",
            "--extern",
            "values=libvalues.rlib",
            "-o",
            "oracle",
        ]),
        "promotion-rustc-program",
    );
    assert!(
        rustc_program.status.success(),
        "{}",
        String::from_utf8_lossy(&rustc_program.stderr)
    );
    s.command(&[
        "build",
        "main.rs",
        "--extern",
        "values=values.flib",
        "-o",
        "program",
    ]);
    let expected = flib_support::run(&mut Command::new(root.join("oracle")), "promotion-oracle");
    let actual = flib_support::run(&mut Command::new(root.join("program")), "promotion-flux");
    assert!(expected.status.success() && actual.status.success());
    assert_eq!(actual.stdout, expected.stdout);

    for constant in ["CALL", "HAS_DROP"] {
        std::fs::write(
            root.join("rejected.rs"),
            format!("pub fn get() -> &'static str {{ values::{constant}.as_str() }}"),
        )
        .unwrap();
        let rustc = flib_support::run(
            Command::new("rustc").current_dir(root).args([
                "--edition=2024",
                "--crate-type=lib",
                "--emit=metadata",
                "rejected.rs",
                "--extern",
                "values=libvalues.rlib",
            ]),
            "promotion-rustc-rejected",
        );
        let flux = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(root)
                .args([
                    "build",
                    "rejected.rs",
                    "--crate-type=lib",
                    "--metadata-only",
                    "--extern",
                    "values=values.flib",
                ]),
            "promotion-flux-rejected",
        );
        for result in [rustc, flux] {
            let errors = String::from_utf8_lossy(&result.stderr);
            assert!(
                !result.status.success() && errors.contains("referencing temporary value"),
                "{constant}: {errors}"
            );
        }
    }
}

#[test]
fn final_link_supplies_generic_requirements_through_a_reexport() {
    use flux_cli::flib::{Archive, Metadata};
    use flux_hir::flib::{Decode, Decoder, digest};

    let s = scratch();
    for (file, text) in [
        (
            "a.rs",
            "pub fn message() -> String { format!(\"{:?}\", [21u16, 34]) }",
        ),
        (
            "b.rs",
            "pub use a::message; pub fn independent() -> u32 { 7 }",
        ),
        (
            "program.rs",
            "fn main() { println!(\"{} {}\", b::independent(), b::message()); }",
        ),
    ] {
        std::fs::write(s.path().join(file), text).unwrap();
    }
    s.command(&["build", "a.rs", "--crate-type", "lib", "-O", "-o", "a.flib"]);
    s.command(&[
        "build",
        "b.rs",
        "--crate-type",
        "lib",
        "-O",
        "--extern",
        "a=a.flib",
        "-o",
        "b.flib",
    ]);
    let compiler = digest(&std::fs::read(env!("CARGO_BIN_EXE_fluxc")).unwrap());
    let requirement_count = |file| {
        let archive = Archive::decode(&std::fs::read(s.path().join(file)).unwrap()).unwrap();
        let metadata = Metadata::decode(&archive.metadata, compiler).unwrap();
        let mut linkage =
            Decoder::new(&metadata.sections.iter().find(|s| s.tag == 9).unwrap().bytes);
        u32::decode(&mut linkage).unwrap();
        String::decode(&mut linkage).unwrap();
        Option::<Vec<u8>>::decode(&mut linkage).unwrap();
        Decoder::new(linkage.blob().unwrap()).length().unwrap()
    };
    assert!(requirement_count("a.flib") > 0);
    assert_eq!(requirement_count("b.flib"), 0);
    for file in ["a.rs", "b.rs"] {
        std::fs::remove_file(s.path().join(file)).unwrap();
    }
    s.command(&[
        "build",
        "program.rs",
        "-O",
        "--extern",
        "b=b.flib",
        "-o",
        "program",
    ]);
    let output = flib_support::run(&mut Command::new(s.path().join("program")), "reexport-run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"7 [21, 34]\n");
}

#[test]
fn decoded_dependency_preserves_roots_constants_types_and_generic_mir() {
    let s = scratch();
    std::fs::write(
        s.path().join("a.rs"),
        r#"
pub struct Token(pub u32);
pub const ID: std::any::TypeId = std::any::TypeId::of::<Token>();
pub const N: usize = 3;
pub const P: &fn(u32) -> u32 = &(u32::count_ones as fn(u32) -> u32);
pub static S: fn(u32) -> u32 = u32::count_ones;
pub trait Counter { fn count(&self, n: u32) -> u32; }
impl Counter for Token { fn count(&self, n: u32) -> u32 { n.count_ones() + self.0 } }
pub const V: &dyn Counter = &Token(5);
pub fn identity<T>(x: T) -> T { x }
pub const fn next(x: usize) -> usize { x + 1 }
pub trait Scalar: Copy { const VALUES: [Self; 2]; }
impl Scalar for u32 { const VALUES: [Self; 2] = [13, 29]; }
pub fn scalar<T: Scalar>(i: usize) -> T {
    let values = &T::VALUES;
    values[i]
}
trait Describe { fn view(&self) -> impl std::fmt::Debug; }
impl Describe for Token {
    fn view(&self) -> impl std::fmt::Debug { (&self.0, self.0) }
}
fn make_token() -> impl Describe { Token(42) }
pub fn describe_token() -> String { format!("{:?}", make_token().view()) }
"#,
    )
    .unwrap();
    std::fs::write(s.path().join("b.rs"), r#"
fn main() {
    assert_eq!(a::ID, std::any::TypeId::of::<a::Token>());
    let value: &dyn std::any::Any = &a::Token(9);
    assert_eq!(value.downcast_ref::<a::Token>().unwrap().0, 9);
    let array: [u8; a::next(a::N)] = [1, 2, 3, 4];
    println!("{} {} {} {} {}", (a::P)(7), (a::S)(15), a::V.count(3), a::identity(42u32), array.len());
    println!("{}", a::describe_token());
    println!("{}", a::scalar::<u32>(1));
}

"#).unwrap();
    // rustc is the behavior oracle, and its private artifact stays outside the Flux path.
    let oracle = flib_support::run(
        Command::new("rustc").current_dir(s.path()).args([
            "--edition=2024",
            "--crate-type=lib",
            "a.rs",
        ]),
        "oracle-library",
    );
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let oracle = flib_support::run(
        Command::new("rustc").current_dir(s.path()).args([
            "--edition=2024",
            "b.rs",
            "--extern",
            "a=liba.rlib",
            "-o",
            "oracle",
        ]),
        "oracle-program",
    );
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let expected = flib_support::run(&mut Command::new(s.path().join("oracle")), "oracle-run");
    s.command(&["build", "a.rs", "--crate-type", "lib", "-o", "a.flib"]);
    std::fs::remove_file(s.path().join("a.rs")).unwrap();
    for optimized in [false, true] {
        let mut args = vec!["build", "b.rs", "--extern", "a=a.flib", "-o", "program"];
        if optimized {
            args.push("-O");
        }
        s.command(&args);
        let actual = flib_support::run(&mut Command::new(s.path().join("program")), "flux-run");
        assert_eq!(actual.status.code(), expected.status.code());
        assert_eq!(actual.stdout, expected.stdout);
    }
}

#[test]
fn unused_local_declarations_are_checked_against_imported_contracts() {
    let s = scratch();
    std::fs::write(
        s.path().join("dep.rs"),
        r#"
#[repr(align(8))] pub struct Aligned(pub u64);
pub trait Super {}
pub trait Sub: Super {}
pub trait Field<K> { type Type: ?Sized; }
"#,
    )
    .unwrap();
    s.command(&["build", "dep.rs", "--crate-type", "lib", "-o", "dep.flib"]);
    let oracle = flib_support::run(
        Command::new("rustc").current_dir(s.path()).args([
            "--edition=2024",
            "--crate-type=lib",
            "dep.rs",
        ]),
        "declaration-oracle-library",
    );
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    std::fs::remove_file(s.path().join("dep.rs")).unwrap();
    for (name, source, accepted, message) in [
        (
            "packed",
            "#[repr(packed)] pub struct Bad(dep::Aligned);",
            true,
            "packed",
        ),
        (
            "supertrait",
            "pub struct Local<'a>(&'a u32); impl dep::Super for Local<'static> {} impl<'a> dep::Sub for Local<'a> {}",
            false,
            "supertrait lifetime requirements",
        ),
        (
            "sized_projection",
            "pub struct Record<T>(T); pub struct Key;
             impl<T> dep::Field<Key> for Record<T> { type Type = T; }
             pub struct Storage<T>(std::mem::MaybeUninit<<Record<T> as dep::Field<Key>>::Type>);",
            true,
            "",
        ),
        (
            "unsized_projection",
            "pub struct Record<T>(T); pub struct Key;
             impl<T> dep::Field<Key> for Record<T> { type Type = [T]; }
             pub struct Storage<T>(std::mem::MaybeUninit<<Record<T> as dep::Field<Key>>::Type>);",
            false,
            "the size for values of type `[T]` cannot be known",
        ),
    ] {
        let file = format!("{name}.rs");
        std::fs::write(s.path().join(&file), source).unwrap();
        let oracle = flib_support::run(
            Command::new("rustc").current_dir(s.path()).args([
                "--edition=2024",
                "--crate-type=lib",
                &file,
                "--extern",
                "dep=libdep.rlib",
            ]),
            "declaration-oracle",
        );
        assert_eq!(oracle.status.success(), accepted, "rustc {name}");
        let artifact = format!("{name}.flib");
        let output = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(s.path())
                .args([
                    "build",
                    &file,
                    "--crate-type",
                    "lib",
                    "--metadata-only",
                    "--extern",
                    "dep=dep.flib",
                    "-o",
                    &artifact,
                ]),
            "declaration-flux",
        );
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), accepted, "{name}: {errors}");
        if !accepted {
            assert!(errors.contains(message), "{name}: {errors}");
        }
        assert_eq!(s.path().join(artifact).exists(), accepted);
    }
}
