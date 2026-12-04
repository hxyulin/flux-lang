// A block that evaluated something diverging, at any depth, never finishes,
// and so may have any type.
#![allow(unreachable_code, unused_must_use, unused_variables)]

struct Pair {
    a: u32,
    b: u32,
}

fn add(a: u32, b: u32) -> u32 {
    a + b
}

fn argument(values: &mut Vec<u32>) -> u32 {
    values.push(return 7);
}

fn tuple(c: bool) -> u32 {
    (c && return 1, add(return 2, 3));
}

fn arms(c: bool) -> u32 {
    let _x: u32 = match c {
        true => return 4,
        false => return 5,
    };
}

fn branches(c: bool) -> u32 {
    let _x: u32 = if c { return 6 } else { return 7 };
}

fn labeled(c: bool) -> u32 {
    'a: {
        if c {
            break 'a;
        }
        return 9;
    }
    8
}

fn else_branch(x: Option<u32>) -> u32 {
    let Some(x) = x else {
        return add(return 11, 1);
    };
    x
}

fn closure() -> u32 {
    let f = || -> u32 {
        [return 5, 6];
    };
    f() + 1
}

fn field() -> u32 {
    let _pair = Pair { a: return 21, b: 2 };
}

fn loops(n: u32) -> u32 {
    for x in 0..n {
        if x == 3 { return x } else { continue };
    }
    while n > 100 {
        return 12;
    }
    99
}

fn main() {
    println!("{} {} {}", argument(&mut vec![]), tuple(true), tuple(false));
    println!("{} {} {}", arms(true), arms(false), branches(true));
    println!("{} {}", labeled(true), labeled(false));
    println!("{} {}", else_branch(None), else_branch(Some(1)));
    println!("{} {} {} {}", closure(), field(), loops(9), loops(1));
}
