// A struct's layout follows the associated types of its fields, so it must
// choose the same `impl` blocks that type checking does.

mod fn_pointer_output {
    trait MyTr {
        type Output;
    }
    impl MyTr for fn() -> u8 {
        type Output = u64;
    }
    struct S<T: MyTr> {
        a: T::Output,
        b: u8,
    }
    pub fn main() {
        let s: S<fn() -> u8> = S {
            a: 0x1122334455667788u64,
            b: 7,
        };
        println!("{} {} {}", s.a, s.b, std::mem::size_of::<S<fn() -> u8>>());
    }
}

mod blanket_fn_output {
    trait Named {
        type Output;
        fn make(&self) -> Self::Output;
    }
    impl<F: Fn() -> u8> Named for F {
        type Output = u64;
        fn make(&self) -> u64 {
            self() as u64 + 0x1_0000_0000
        }
    }
    struct W<T: Named> {
        v: T::Output,
        tag: u8,
    }
    fn wrap<T: Named>(t: T) -> W<T> {
        W {
            v: t.make(),
            tag: 9,
        }
    }
    pub fn main() {
        let w = wrap(|| 5u8);
        println!("{} {}", w.v, w.tag);
    }
}

mod enum_of_outputs {
    trait Out {
        type Output;
        fn run(self) -> Self::Output;
    }
    impl Out for fn(u8) -> u8 {
        type Output = [u64; 3];
        fn run(self) -> [u64; 3] {
            [self(1) as u64, 2, 3]
        }
    }
    fn double(x: u8) -> u8 {
        x * 2
    }
    enum E<T: Out> {
        A(T::Output),
        B(u8),
    }
    pub fn main() {
        let e: E<fn(u8) -> u8> = E::A((double as fn(u8) -> u8).run());
        match e {
            E::A(v) => println!("{} {} {}", v[0], v[1], v[2]),
            E::B(b) => println!("{b}"),
        }
        let t: (<fn(u8) -> u8 as Out>::Output, u8) = ([7, 8, 9], 1);
        println!("{} {}", t.0[2], t.1);
    }
}

mod object_argument {
    trait Foo<T> {
        fn get(&self) -> T;
    }
    trait Tr {
        type Out;
    }
    impl<T> Tr for Box<dyn Foo<T>> {
        type Out = T;
    }
    struct S<X: Tr> {
        a: X::Out,
        b: u8,
    }
    struct Five;
    impl Foo<u64> for Five {
        fn get(&self) -> u64 {
            5
        }
    }
    pub fn main() {
        let s: S<Box<dyn Foo<u64>>> = S {
            a: 0x1122334455667788u64,
            b: 1,
        };
        println!(
            "{} {} {}",
            s.a,
            s.b,
            std::mem::size_of::<S<Box<dyn Foo<u64>>>>()
        );
    }
}

mod generic_object_argument {
    trait Foo<T> {
        fn get(&self) -> T;
    }
    trait Tr {
        type Out;
    }
    impl<T> Tr for Box<dyn Foo<T>> {
        type Out = T;
    }
    struct S<X: Tr> {
        a: X::Out,
        b: u8,
    }
    fn total<X: Tr<Out = u64>>(s: &S<X>) -> u64 {
        s.a + s.b as u64
    }
    pub fn main() {
        let s: S<Box<dyn Foo<u64>>> = S { a: 40u64, b: 2 };
        println!("{}", total(&s));
    }
}

mod equality_bound {
    trait Src {
        type Out;
    }
    trait Mid {
        type M;
    }
    impl<T: Src<Out = u8>> Mid for T {
        type M = u8;
    }
    struct A;
    struct B;
    impl Src for A {
        type Out = u8;
    }
    impl Src for B {
        type Out = u16;
    }
    impl Mid for B {
        type M = u64;
    }
    struct S<T: Mid> {
        a: T::M,
        b: u8,
    }
    pub fn main() {
        let s = S::<B> {
            a: 0x1122334455667788,
            b: 7,
        };
        println!("{:x} {} {}", s.a, s.b, std::mem::size_of::<S<B>>());
        let s = S::<A> { a: 5, b: 7 };
        println!("{:x} {} {}", s.a, s.b, std::mem::size_of::<S<A>>());
    }
}

mod nested_equality_bound {
    trait Src {
        type Out;
    }
    trait X {}
    impl<T: Src<Out = u8>> X for T {}
    trait Mid {
        type M;
    }
    impl<T: X> Mid for T {
        type M = u8;
    }
    struct A;
    struct B;
    impl Src for A {
        type Out = u8;
    }
    impl Src for B {
        type Out = u16;
    }
    impl Mid for B {
        type M = u64;
    }
    struct S<T: Mid> {
        a: T::M,
        b: u8,
    }
    pub fn main() {
        let s = S::<B> {
            a: 0x1122334455667788,
            b: 7,
        };
        println!("{:x} {} {}", s.a, s.b, std::mem::size_of::<S<B>>());
    }
}

mod implicit_sized {
    trait Mid {
        type M;
    }
    impl<T> Mid for T {
        type M = u8;
    }
    impl Mid for str {
        type M = u64;
    }
    struct S<T: Mid + ?Sized> {
        a: T::M,
        b: u8,
    }
    pub fn main() {
        let s = S::<str> {
            a: 0x1122334455667788,
            b: 7,
        };
        println!("{:x} {} {}", s.a, s.b, std::mem::size_of::<S<str>>());
    }
}

mod binder {
    trait Mid {
        type M;
    }
    impl Mid for for<'a> fn(&'a u8) {
        type M = u8;
    }
    impl Mid for fn(&'static u8) {
        type M = u64;
    }
    struct S<T: Mid> {
        a: T::M,
        b: u8,
    }
    pub fn main() {
        let s = S::<fn(&'static u8)> {
            a: 0x1122334455667788,
            b: 7,
        };
        println!(
            "{:x} {} {}",
            s.a,
            s.b,
            std::mem::size_of::<S<fn(&'static u8)>>()
        );
    }
}

fn main() {
    fn_pointer_output::main();
    blanket_fn_output::main();
    enum_of_outputs::main();
    object_argument::main();
    generic_object_argument::main();
    equality_bound::main();
    nested_equality_bound::main();
    implicit_sized::main();
    binder::main();
}
