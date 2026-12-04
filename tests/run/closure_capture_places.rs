// The places closures capture, as rustc's capture analysis shortens them.

// What a packed struct's fields are captured with: the struct, unless moved.
mod packed {
    #[derive(Clone, Copy)]
    #[repr(C, packed)]
    struct Inner {
        a: u8,
        b: u16,
    }
    #[repr(C, packed)]
    struct Header {
        tag: u8,
        len: u32,
        inner: Inner,
        name: [u8; 3],
    }
    struct Wrap<'a> {
        h: &'a mut Header,
        n: i32,
    }
    #[repr(packed(2))]
    struct S2 {
        a: u8,
        s: String,
    }
    struct D(&'static str);
    impl Drop for D {
        fn drop(&mut self) {
            println!("drop {}", self.0);
        }
    }
    #[repr(packed)]
    struct P {
        a: D,
        b: D,
        n: u32,
    }
    pub fn run() {
        let mut h = Header {
            tag: 1,
            len: 2,
            inner: Inner { a: 3, b: 4 },
            name: *b"abc",
        };
        {
            let w = Wrap { h: &mut h, n: 1 };
            let mut c = || {
                w.h.len += 5;
                w.h.inner.b = 9;
                w.n
            };
            println!("{}", c());
            println!("{}", c());
        }
        let c = move || {
            let l = h.len;
            l + u32::from(h.inner.b) + u32::from(h.tag) + u32::from(h.name[1])
        };
        println!("{}", c());
        let s = S2 {
            a: 1,
            s: String::from("x"),
        };
        let c = || {
            let t = s.s;
            t.len()
        };
        println!("{}", c());
        println!("{}", s.a);
        let p = P {
            a: D("pa"),
            b: D("pb"),
            n: 7,
        };
        {
            let c = move || p.n + 1;
            println!("{}", c());
        }
        println!("after");
        let p = P {
            a: D("qa"),
            b: D("qb"),
            n: 7,
        };
        {
            let c = || {
                let x = p.a;
                println!("{}", x.0);
            };
            c();
            println!("called");
        }
        println!("end {}", { p.n });
    }
}

// Only the fields a struct update takes from its base are captured.
mod update {
    struct D(&'static str);
    impl Drop for D {
        fn drop(&mut self) {
            println!("drop {}", self.0);
        }
    }
    struct S {
        a: D,
        b: i32,
        c: D,
    }
    #[derive(Clone)]
    struct N {
        x: i32,
        y: i32,
        s: String,
    }
    struct O {
        n: N,
        t: String,
    }
    fn make() -> N {
        N {
            x: 1,
            y: 2,
            s: String::from("made"),
        }
    }
    pub fn run() {
        {
            let base = S {
                a: D("a"),
                b: 1,
                c: D("c"),
            };
            let c = || S {
                a: D("new"),
                ..base
            };
            println!("built");
            let s = c();
            println!("{}", s.b);
            println!("{}", base.a.0);
        }
        println!("--");
        {
            let base = S {
                a: D("a2"),
                b: 1,
                c: D("c2"),
            };
            let c = || S {
                a: D("n1"),
                b: 2,
                c: D("n2"),
                ..base
            };
            c();
            c();
            println!("{}", base.b);
        }
        println!("--");
        let o = O {
            n: make(),
            t: String::from("t"),
        };
        let c = || N {
            s: String::from("z"),
            ..o.n
        };
        println!("{} {} {}", c().x, c().y, c().s);
        println!("{}{}", o.n.s, o.t);
        let c = || N { x: 5, ..make() };
        println!("{}{}{}", c().x, c().y, c().s);
        let r = &o;
        let c = || N {
            s: String::new(),
            ..r.n
        };
        println!("{}", c().y + r.n.x);
        let arr = [make(), make()];
        let c = |i: usize| N {
            s: String::new(),
            ..arr[i]
        };
        println!("{}", c(1).x);
        let b = Box::new(make());
        let c = || N {
            s: String::new(),
            ..*b
        };
        println!("{}", c().x);
        let c = move || N { x: 0, ..*b };
        println!("{}", c().s);
    }
}

// Changing what a `&mut` refers to does not need its binding to be `mut`.
mod unique {
    struct W<'a> {
        r: &'a mut i32,
        n: i32,
    }
    struct In<'a> {
        r: &'a mut Vec<i32>,
    }
    fn show(w: &W) -> i32 {
        *w.r + w.n
    }
    struct S2 {
        a: i32,
    }
    pub fn run() {
        let mut a = 1;
        let w = W { r: &mut a, n: 2 };
        let mut c = || {
            show(&w);
            *w.r += 1;
            show(&w)
        };
        println!("{}", c());
        let mut v = vec![1];
        let o = Some(In { r: &mut v });
        let mut c = || {
            if let Some(In { r }) = &o {
                println!("{}", r.len());
            }
        };
        c();
        let mut z = S2 { a: 1 };
        let o = Some(&mut z);
        let mut c = || {
            if let Some(S2 { a }) = o {
                *a += 1;
                println!("{a}");
            }
        };
        c();
        let mut z = S2 { a: 1 };
        let o = (Some(&mut z), 3);
        let mut c = || {
            if let (Some(&mut S2 { ref mut a }), _) = o {
                *a += 1;
                println!("{a}");
            }
        };
        c();
        c();
        let mut x = 5;
        let r = &mut x;
        let rr = &r;
        println!("{}", **rr);
        let t = (&mut x, 1);
        let mut outer = || {
            let mut inner = || {
                *t.0 += t.1;
            };
            inner();
            let _q = &t;
        };
        outer();
        outer();
        println!("{x}");
    }
}

// The fields of an enum with one variant are captured apart.
mod enums {
    struct D(&'static str);
    impl Drop for D {
        fn drop(&mut self) {
            println!("drop {}", self.0);
        }
    }
    enum E {
        A(D, D, u8),
    }
    enum R {
        F { x: D, y: (D, u8) },
    }
    enum G<T> {
        V(T, T),
    }
    enum U {
        Only,
    }
    enum M {
        A(D, u8),
        #[allow(dead_code)]
        B,
    }
    struct H {
        e: E,
        o: u8,
    }
    pub fn run() {
        let e = E::A(D("e0"), D("e1"), 3);
        {
            let c = || {
                let E::A(a, _, n) = e;
                println!("{} {}", a.0, n);
            };
            c();
            println!("c");
        }
        let E::A(_, ref b, _) = e;
        println!("{}", b.0);
        let r = R::F {
            x: D("x"),
            y: (D("y"), 1),
        };
        {
            let c = move || {
                let R::F { y: (ref d, n), .. } = r;
                println!("{}{}", d.0, n);
            };
            c();
        }
        println!("r");
        let mut g = G::V(String::from("p"), String::from("q"));
        {
            let G::V(ref mut a, _) = g;
            let c = || {
                let G::V(_, ref b) = g;
                println!("{b}");
            };
            c();
            a.push('!');
            c_(a);
        }
        let mut inc = || {
            let G::V(a, _) = &mut g;
            a.push('?');
        };
        inc();
        inc();
        let G::V(a, b) = &g;
        println!("{a}{b}");
        let h = H {
            e: E::A(D("h0"), D("h1"), 1),
            o: 9,
        };
        {
            let c = || match h.e {
                E::A(_, _, n) => n + h.o,
            };
            println!("{}", c());
        }
        {
            let rh = &h;
            let c = || match rh.e {
                E::A(ref d, ..) => println!("{}", d.0),
            };
            c();
        }
        let nested = G::V(E::A(D("n0"), D("n1"), 1), E::A(D("n2"), D("n3"), 2));
        {
            let outer = || {
                let inner = || {
                    let G::V(E::A(d, ..), _) = nested;
                    println!("in {}", d.0);
                };
                inner();
            };
            outer();
        }
        println!("nested");
        let u = U::Only;
        let c = || match u {
            U::Only => 1,
        };
        println!("{}", c());
        let m = M::A(D("m"), 2);
        {
            let c = || match m {
                M::A(ref d, n) => println!("{}{}", d.0, n),
                M::B => {}
            };
            c();
        }
        let bx = Box::new(E::A(D("b0"), D("b1"), 4));
        {
            let c = || match *bx {
                E::A(ref d, _, n) => println!("{}{}", d.0, n),
            };
            c();
        }
        {
            let mut e2 = E::A(D("s0"), D("s1"), 1);
            let mut c = || {
                let E::A(_, _, n) = &mut e2;
                *n += 1;
            };
            c();
            c();
            let E::A(_, _, n) = e2;
            println!("{n}");
        }
        let x: Result<D, std::convert::Infallible> = Ok(D("ok"));
        {
            let c = || {
                let Ok(ref d) = x;
                println!("{}", d.0);
            };
            c();
        }
        println!("end");
    }
    fn c_(a: &mut String) {
        a.push('-');
    }
}

fn main() {
    packed::run();
    update::run();
    unique::run();
    enums::run();
}
