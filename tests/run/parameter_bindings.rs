// Names bound by parameters: once per parameter list, whatever the pattern,
// with the hygiene of macro definitions.
enum Wrap {
    A(i32),
    B(i32),
}

struct S;

impl S {
    fn method(&self, (Wrap::A(v) | Wrap::B(v), _): (Wrap, u8)) -> i32 {
        v
    }
}

fn either((Ok(x) | Err(x)): Result<i32, i32>, y: i32) -> i32 {
    x + y
}

macro_rules! add {
    ($a:ident) => {
        fn add(x: i32, $a: i32) -> i32 {
            x * 10 + $a
        }
    };
}
add!(x);

fn main() {
    println!("{} {}", either(Err(4), 1), either(Ok(2), 3));
    println!("{} {}", S.method((Wrap::A(5), 0)), S.method((Wrap::B(3), 0)));
    println!("{}", add(1, 2));
    let closure = |(Ok(x) | Err(x)): Result<i32, i32>, y: i32| x - y;
    println!("{}", closure(Ok(9), 2));
}
