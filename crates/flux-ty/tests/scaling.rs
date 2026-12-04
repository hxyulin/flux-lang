//! Type checking takes time linear in the program: four times as many
//! `impl` blocks, supertraits, associated types, generic calls, statements
//! or errors take about four times as long. Only checking is timed;
//! lowering has its own tests in `flux-hir`.

#[path = "../../flux-syntax/tests/support/scaling.rs"]
mod scaling;

use flux_hir::Hir;
use scaling::{assert_scales, repeat};

/// The program `text`, lowered, which must be clean.
fn lowered(text: String) -> Hir {
    let (_, _, hir) = flux_hir::lower_text("main.rs", &text);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics.first());
    hir
}

/// Checks `hir`, which must be clean unless `errors`.
fn check(hir: &Hir, errors: bool) {
    let typed = flux_ty::check_file(hir);
    let first = typed.diagnostics.first();
    assert_eq!(!typed.diagnostics.is_empty(), errors, "{first:?}");
}

/// Modules with a struct, an inherent `impl` block, a trait and its
/// `impl` block, and methods called through both and through a bound.
#[test]
fn many_impls() {
    let make = |n| {
        let items = repeat(n, |i| {
            format!(
                "mod m{i} {{\n\
                 struct S(i32);\n\
                 trait Tr {{ fn f(&self) -> i32; }}\n\
                 impl S {{ fn get(&self) -> i32 {{ self.0 }} }}\n\
                 impl Tr for S {{ fn f(&self) -> i32 {{ self.get() + {i} }} }}\n\
                 fn call<T: Tr>(t: &T) -> i32 {{ t.f() }}\n\
                 fn g(s: S) -> i32 {{ s.f() + call(&s) }}\n\
                 }}"
            )
        });
        lowered(format!("{items}fn main() {{}}\n"))
    };
    assert_scales("impl blocks", 300, make, |hir| check(hir, false));
}

/// Type aliases that each name the next. Each use once expanded every alias
/// after it again, and a long chain overflowed the stack.
#[test]
fn alias_chain() {
    let make = |n| {
        let aliases = repeat(n, |i| format!("type A{i}<'a> = A{}<'a>;\n", i + 1));
        lowered(format!(
            "{aliases}type A{n}<'a> = &'a u8;\nfn f(x: A0<'_>) -> u8 {{ *x }}\nfn main() {{}}\n"
        ))
    };
    assert_scales("aliases", 2000, make, |hir| check(hir, false));
}

/// Traits in one module, each with a method called in a body of its
/// own. Each body once listed the traits in scope, comparing each with
/// those found before it, and each call looked through them all for the
/// method's name; a module's traits are now listed once, and a call
/// looks through those with the name if they are fewer.
#[test]
fn many_traits_in_scope() {
    let make = |n| {
        let items = repeat(n, |i| {
            format!(
                "struct S{i}(i32);\n\
                 trait Tr{i} {{ fn f{i}(&self) -> i32; }}\n\
                 impl Tr{i} for S{i} {{ fn f{i}(&self) -> i32 {{ self.0 }} }}\n\
                 fn g{i}(s: S{i}) -> i32 {{ s.f{i}() }}"
            )
        });
        lowered(format!("{items}fn main() {{}}\n"))
    };
    assert_scales("traits in scope", 200, make, |hir| check(hir, false));
}

/// `impl` blocks of one trait, for different structs, and calls that
/// need them. Every block was once compared with every earlier one for
/// overlap, every goal looked through all of them, and every call of
/// the trait's method queued every block's for checking; blocks are now
/// found by the outermost constructor of their type, as rustc's are.
#[test]
fn many_impls_of_one_trait() {
    let make = |n| {
        let items = repeat(n, |i| {
            format!(
                "struct S{i}(i32);\n\
                 impl Tr for S{i} {{ fn f(&self) -> i32 {{ self.0 + {i} }} }}\n\
                 fn g{i}(s: S{i}) -> i32 {{ s.f() + call(&s) }}"
            )
        });
        lowered(format!(
            "trait Tr {{ fn f(&self) -> i32; }}\n\
             fn call<T: Tr>(t: &T) -> i32 {{ t.f() }}\n{items}fn main() {{}}\n"
        ))
    };
    assert_scales("impl blocks of one trait", 200, make, |hir| {
        check(hir, false)
    });
}

/// A trait with `n` supertraits, and a few functions bounded by it that
/// call methods of its supertraits: elaborating a bound once compared
/// each supertrait with all before it.
#[test]
fn many_supertraits() {
    let make = |n| {
        let traits = repeat(n, |i| {
            format!("trait T{i}: Base {{ fn m{i}(&self) -> i32; }}")
        });
        let impls = repeat(n, |i| {
            format!("impl T{i} for S {{ fn m{i}(&self) -> i32 {{ {i} }} }}")
        });
        let supertraits: Vec<String> = (0..n).map(|i| format!("T{i}")).collect();
        let fns = repeat(8, |k| {
            format!(
                "fn f{k}<X: All>(x: &X) -> i32 {{ x.base() + x.m{}() }}",
                k * (n - 1) / 7
            )
        });
        lowered(format!(
            "trait Base {{ fn base(&self) -> i32; }}\n{traits}\
             trait All: {} {{}}\n\
             struct S;\n\
             impl Base for S {{ fn base(&self) -> i32 {{ 0 }} }}\n{impls}\
             impl All for S {{}}\n{fns}\
             fn main() {{ f0(&S); }}\n",
            supertraits.join(" + "),
        ))
    };
    assert_scales("supertraits", 300, make, |hir| check(hir, false));
}

/// A trait with `n` associated types bounded by the trait itself, as
/// ndarray's `Dimension` is, and a function naming each: adding their
/// bounds to every function's, four levels deep, once took time in the
/// fourth power of `n`.
#[test]
fn many_bounded_associated_types() {
    let make = |n| {
        let types = repeat(n, |i| format!("    type A{i}: Dim;"));
        let defs = repeat(n, |i| format!("    type A{i} = S;"));
        let fns = repeat(n, |i| {
            format!("fn f{i}<D: Dim>(d: &D, a: &D::A{i}) -> i32 {{ d.ndim() + a.ndim() }}")
        });
        lowered(format!(
            "trait Dim {{\n{types}    fn ndim(&self) -> i32;\n}}\n\
             struct S;\n\
             impl Dim for S {{\n{defs}    fn ndim(&self) -> i32 {{ 1 }}\n}}\n\
             {fns}fn main() {{}}\n"
        ))
    };
    assert_scales("bounded associated types", 100, make, |hir| {
        check(hir, false)
    });
}

/// Generic functions that call each other, each with bounds.
#[test]
fn many_generic_calls() {
    let make = |n| {
        let fns = repeat(n, |i| {
            format!(
                "fn f{}<T: Copy + Tr>(t: T) -> i32 {{ f{i}(t) + t.get() }}",
                i + 1
            )
        });
        lowered(format!(
            "trait Tr {{ fn get(&self) -> i32; }}\n\
             impl Tr for i32 {{ fn get(&self) -> i32 {{ *self }} }}\n\
             fn f0<T: Copy + Tr>(t: T) -> i32 {{ t.get() }}\n{fns}\
             fn main() {{ f{n}(1); }}\n"
        ))
    };
    assert_scales("generic calls", 300, make, |hir| check(hir, false));
}

/// Each statement names the binding just before it.
#[test]
fn long_body() {
    let make = |n| {
        let body = repeat(n, |i| {
            format!(
                "    let x{} = if x{i} > {i} {{ x{i} - 1 }} else {{ x{i} + 1 }};",
                i + 1
            )
        });
        lowered(format!(
            "fn f(x0: i32) -> i32 {{\n{body}    x{n}\n}}\nfn main() {{}}\n"
        ))
    };
    assert_scales("statements in a body", 1000, make, |hir| check(hir, false));
}

/// `impl` blocks of a trait for types that do not exist, and functions
/// returning the wrong type: an error each. Resolving the type of each
/// block once gave a file to every error so far.
#[test]
fn many_errors() {
    let make = |n| {
        let items = repeat(n, |i| {
            format!(
                "impl Tr for Missing{i} {{}}\n\
                 fn f{i}(x: i32) -> bool {{ x }}"
            )
        });
        let text = format!("trait Tr {{}}\n{items}fn main() {{}}\n");
        flux_hir::lower_text("main.rs", &text).2
    };
    assert_scales("errors", 1000, make, |hir| check(hir, true));
}

/// Generic arguments and substituted fields can reach the same stored type.
/// Rewalking both paths at every wrapper makes outlives traversal quadratic.
#[test]
fn nested_storage_outlives() {
    use flux_ty::{Ty, TyKind};
    let hir = lowered("trait Value { type Stored; } struct Storage<T:Value>(T::Stored); struct Wrap<T>(T); fn storage_probe<T:Value>(_:Storage<T>) {} fn main() {}".to_owned());
    let (sigs, errors) = flux_ty::signatures(&hir.items);
    assert!(errors.is_empty(), "{errors:?}");
    let (wrapper, data) = hir
        .items
        .structs
        .iter()
        .find(|(_, s)| s.name.as_str() == "Wrap")
        .unwrap();
    let (inspect, _) = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| f.name.as_str() == "storage_probe")
        .unwrap();
    let leaf = sigs.fns[inspect].params[0];
    assert_scales(
        "nested stored outlives",
        40,
        |n| {
            let mut ty = leaf;
            for _ in 0..n {
                ty = Ty::adt(wrapper, data.name, &[ty]);
            }
            ty
        },
        |&ty| {
            for _ in 0..64 {
                let components = flux_ty::regions::outlives_type_components(&hir.items, &sigs, ty);
                assert!(
                    components
                        .iter()
                        .any(|ty| matches!(ty.kind(), TyKind::Alias(_))),
                    "{components:?}, leaf {leaf:?}"
                );
            }
        },
    );
}

#[test]
fn recursive_storage_paths_preserve_nested_projections() {
    use flux_ty::TyKind;
    let hir = lowered(
        "trait Value { type Stored:Value; }
        struct R<T:Value>(Box<G<T>>, T::Stored);
        struct G<T:Value>(Box<R<T::Stored>>);
        struct Pair<T:Value>(R<T>, G<T>);
        fn storage_probe<T:Value>(_:Pair<T>) {} fn main() {}"
            .to_owned(),
    );
    let (sigs, errors) = flux_ty::signatures(&hir.items);
    assert!(errors.is_empty(), "{errors:?}");
    let (probe, _) = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| f.name.as_str() == "storage_probe")
        .unwrap();
    let components =
        flux_ty::regions::outlives_type_components(&hir.items, &sigs, sigs.fns[probe].params[0]);
    assert!(
        components
            .iter()
            .any(|ty| matches!(ty.kind(), TyKind::Alias(alias)
        if matches!(alias.args[0].kind(), TyKind::Alias(_)))),
        "{components:?}"
    );
}

/// Both sides of each diamond reach the same stored associated type. Once
/// a visit finishes without an ancestor cutoff, the other paths can reuse it.
#[test]
fn shared_storage_outlives_paths() {
    use flux_ty::TyKind;
    use std::fmt::Write;

    let make = |n| {
        let mut source =
            String::from("trait Value { type Stored; } struct Node0<T: Value>(T::Stored);");
        for index in 1..=n {
            let previous = index - 1;
            write!(
                source,
                "struct Left{index}<T: Value>(Node{previous}<T>);
                 struct Right{index}<T: Value>(Node{previous}<T>);
                 struct Node{index}<T: Value>(Left{index}<T>, Right{index}<T>);",
            )
            .unwrap();
        }
        write!(
            source,
            "fn probe<T: Value>(_: Node{n}<T>) {{}} fn main() {{}}"
        )
        .unwrap();
        let hir = lowered(source);
        let (sigs, errors) = flux_ty::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (probe, _) = hir
            .items
            .functions
            .iter()
            .find(|(_, function)| function.name.as_str() == "probe")
            .unwrap();
        let ty = sigs.fns[probe].params[0];
        (hir.items, sigs, ty)
    };
    assert_scales("shared stored outlives", 4, make, |(items, sigs, ty)| {
        for _ in 0..32 {
            let components = flux_ty::regions::outlives_type_components(items, sigs, *ty);
            assert!(
                components
                    .iter()
                    .any(|ty| matches!(ty.kind(), TyKind::Alias(_))),
                "{components:?}"
            );
        }
    });
}

#[test]
fn shared_projection_outlives_paths_keep_each_region_row() {
    use std::fmt::Write;

    let make = |n| {
        let mut source = String::from(
            "trait Value<'a> { type Stored; }
             struct Node0<'a, T: Value<'a>>(<T as Value<'a>>::Stored);",
        );
        for index in 1..=n {
            let previous = index - 1;
            write!(
                source,
                "struct Left{index}<'a, T: Value<'a>>(Node{previous}<'a, T>);
                 struct Right{index}<'a, T: Value<'a>>(Node{previous}<'a, T>);
                 struct Node{index}<'a, T: Value<'a>>(Left{index}<'a, T>, Right{index}<'a, T>);",
            )
            .unwrap();
        }
        write!(
            source,
            "fn probe<'a, 'b, 'c, T: Value<'b>>(
                 _: (&'a Node{n}<'b, T>, &'c Node{n}<'b, T>)
             ) {{}} fn main() {{}}"
        )
        .unwrap();
        let hir = lowered(source);
        let (sigs, errors) = flux_ty::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (probe, _) = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap();
        (hir.items, sigs, probe)
    };
    assert_scales(
        "shared projection outlives",
        4,
        make,
        |(items, sigs, probe)| {
            let mut row = sigs.regions.fns[*probe].params[0].to_vec();
            assert_eq!(row.len(), 4);
            // Aliases with the same erased type can carry different inputs after
            // instantiation. Exercise both rows within the same traversal.
            row[3] = flux_ty::regions::Region::Static;
            for _ in 0..16 {
                let requirements = flux_ty::regions::type_projection_outlives(
                    items,
                    sigs,
                    sigs.fns[*probe].params[0],
                    &row,
                );
                assert_eq!(requirements.len(), 2, "{requirements:?}");
                assert_eq!(requirements[0].ty, requirements[1].ty);
                for (requirement, pair) in requirements.iter().zip(row.as_chunks::<2>().0) {
                    assert_eq!(requirement.target, pair[0]);
                    assert_eq!(requirement.regions.as_ref(), &pair[1..]);
                }
            }
        },
    );
}

#[test]
fn projection_outlives_cache_distinguishes_lifetime_rows() {
    use flux_ty::regions::{Region, type_projection_outlives, with_projection_outlives_cache};

    let hir = lowered(
        "trait Value<'a> { type Stored; }
         struct Wrap<'a, T: Value<'a>>(<T as Value<'a>>::Stored);
         fn probe<'a, 'b, T: Value<'b>>(_: &'a Wrap<'b, T>) {}
         fn main() {}"
            .into(),
    );
    let (sigs, errors) = flux_ty::signatures(&hir.items);
    assert!(errors.is_empty(), "{errors:?}");
    let (probe, _) = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| f.name.as_str() == "probe")
        .unwrap();
    let ty = sigs.fns[probe].params[0];
    let original = &sigs.regions.fns[probe].params[0];
    let mut changed = original.to_vec();
    changed[1] = Region::Static;
    let original_outlives = type_projection_outlives(&hir.items, &sigs, ty, original);
    let changed_outlives = type_projection_outlives(&hir.items, &sigs, ty, &changed);
    assert_ne!(original_outlives, changed_outlives);
    with_projection_outlives_cache(&hir.items, &sigs, || {
        for (row, expected) in [
            (&original[..], &original_outlives),
            (&changed[..], &changed_outlives),
            (&original[..], &original_outlives),
        ] {
            assert_eq!(
                &type_projection_outlives(&hir.items, &sigs, ty, row),
                expected
            );
        }
    });
}

/// Concrete recursive HIR types form many field paths but store no hidden
/// associated outputs. Their traversal must depend on declarations, not paths.
#[test]
fn recursive_nominal_outlives_paths() {
    use flux_ty::Ty;
    let make = |n| {
        let text = repeat(n, |i| {
            format!(
                "struct N{i}(*const N{}, *const N{});",
                (i + 1) % n,
                (i + 2) % n
            )
        });
        let hir = lowered(format!("{text} fn main() {{}}"));
        let (sigs, errors) = flux_ty::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (id, definition) = hir
            .items
            .structs
            .iter()
            .find(|(_, s)| s.name.as_str() == "N0")
            .unwrap();
        let ty = Ty::adt(id, definition.name, &[]);
        (hir.items, sigs, ty)
    };
    assert_scales(
        "recursive nominal outlives",
        3,
        make,
        |(items, sigs, ty)| {
            for _ in 0..32 {
                assert!(flux_ty::regions::outlives_type_components(items, sigs, *ty).is_empty());
            }
        },
    );
}
