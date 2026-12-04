// When call operands, scrutinee temporaries, closure parameters and extended
// temporaries drop.
use std::cell::RefCell;

struct D(&'static str);

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

impl D {
    fn none(&self) -> Option<D> {
        None
    }

    fn some(&self) -> Option<D> {
        Some(D("some"))
    }

    fn take(self, _: D) -> D {
        D("took")
    }

    fn by_ref(&self) -> &D {
        self
    }
}

struct Pair {
    a: D,
    b: D,
}

fn two(_: D, _: D) {}

fn keep(_: &D, _: D) -> D {
    D("kept")
}

fn operands() -> Option<()> {
    two(D("operand"), D("temporary").none()?);
    Some(())
}

fn nested() -> Option<()> {
    two(D("outer"), keep(D("t1").by_ref(), D("t2").none()?));
    Some(())
}

fn fields() -> Option<Pair> {
    Some(Pair {
        a: D("a"),
        b: D("b").none()?,
    })
}

fn tuple() -> Option<(D, D, D)> {
    Some((D("a"), D("t").some()?, D("u").none()?))
}

fn receiver() -> Option<D> {
    Some(D("receiver").take(D("t").none()?))
}

fn leave_loop() {
    loop {
        two(
            D("l"),
            if D("c").none().is_none() {
                break;
            } else {
                D("e")
            },
        );
    }
    println!("after the loop");
}

fn closures() {
    let f = |a: D, _: D, (b, _): (D, D), Pair { a: ref x, .. }: Pair, c: D| {
        println!("body {} {} {} {}", a.0, b.0, x.0, c.0);
    };
    let pair = Pair {
        a: D("5"),
        b: D("6"),
    };
    f(D("1"), D("2"), (D("3"), D("4")), pair, D("7"));
    let early = |_: D, a: D, leave: bool| {
        if leave {
            return 1;
        }
        drop(a);
        println!("middle");
        2
    };
    println!("{}", early(D("8"), D("9"), true));
    println!("{}", early(D("10"), D("11"), false));
}

fn index_temporaries() {
    let v = [10, 20, 30];
    let at = RefCell::new(1usize);
    let r = &v[*at.borrow()];
    *at.borrow_mut() = 2;
    println!("{r} {}", at.borrow());
}

fn chain_temporaries() {
    let cell = RefCell::new(vec![1, 2, 3]);
    if let Some(x) = Some(1)
        && cell.borrow().len() > 2
    {
        cell.borrow_mut().push(x);
    }
    println!("{}", cell.borrow().len());
}

enum Held<'a> {
    Tuple(&'a D, u8),
}

type Alias<'a> = Held<'a>;

struct Wrapper<'a>(&'a D);

fn extended() {
    let some = Some(&D("in Some"));
    let held = Held::Tuple(&D("in a variant"), 3);
    let wrapper = Wrapper(&D("in a struct"));
    let parts = (Some(Some(&D("nested"))), [Some(&D("in an array"))]);
    println!("{}", some.unwrap().0);
    let Held::Tuple(d, n) = held;
    println!("{} {n} {}", d.0, wrapper.0.0);
    println!("{} {}", parts.0.unwrap().unwrap().0, parts.1[0].unwrap().0);
}

/// rustc extends the operands of constructors named directly only.
fn not_extended() {
    let _alias = Alias::Tuple(&D("through an alias"), 1);
    let _qualified = <Held<'_>>::Tuple(&D("through a qualified path"), 2);
    println!("end of not_extended");
}

fn main() {
    operands();
    println!("--");
    nested();
    println!("--");
    fields();
    println!("--");
    tuple();
    println!("--");
    receiver();
    println!("--");
    leave_loop();
    closures();
    index_temporaries();
    chain_temporaries();
    extended();
    not_extended();
}
