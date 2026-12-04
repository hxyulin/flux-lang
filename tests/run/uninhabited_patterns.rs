// Patterns need not cover values that cannot exist, however deep in the
// value matched, and arrays are matched by the elements patterns name.

use std::convert::Infallible;

enum Void {}

struct Reply {
    value: Result<u8, Void>,
}

fn nested(x: Result<Result<u8, Void>, u8>) -> u8 {
    match x {
        Ok(Ok(v)) => v,
        Err(e) => e,
    }
}

fn pair(a: Result<u8, Infallible>, b: Result<u8, Infallible>) -> u8 {
    let (Ok(x), Ok(y)) = (a, b);
    x + y
}

fn field(reply: Reply) -> u8 {
    let Ok(v) = reply.value;
    v
}

fn element(x: [Result<u8, Void>; 2]) -> u8 {
    let [Ok(a), Ok(b)] = x;
    a * b
}

fn none(x: Option<[Void; 1]>) -> &'static str {
    let None = x;
    "none"
}

fn ends(buffer: &[u8; 4096]) -> &'static str {
    match buffer {
        [0, .., 0] => "both",
        [0, ..] => "first",
        [.., 0] => "last",
        [_, 1, ..] => "second",
        _ => "neither",
    }
}

fn overlap(x: [bool; 3]) -> u8 {
    match x {
        [true, true, ..] => 1,
        [.., true, true] => 2,
        [_, false, _] => 3,
        [false, true, false] => 4,
    }
}

fn main() {
    println!("{} {}", nested(Ok(Ok(3))), nested(Err(4)));
    println!("{}", pair(Ok(1), Ok(2)));
    println!("{}", field(Reply { value: Ok(5) }));
    println!("{}", element([Ok(2), Ok(3)]));
    println!("{}", none(None));
    let closure = |(Ok(v), n): (Result<u8, Void>, u8)| v + n;
    println!("{}", closure((Ok(1), 2)));
    let mut buffer = [7; 4096];
    println!("{}", ends(&buffer));
    buffer[1] = 1;
    println!("{}", ends(&buffer));
    buffer[4095] = 0;
    println!("{}", ends(&buffer));
    buffer[0] = 0;
    println!("{}", ends(&buffer));
    for i in 0..8 {
        print!("{}", overlap([i & 1 != 0, i & 2 != 0, i & 4 != 0]));
    }
    println!();
}
