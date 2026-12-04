// Float literals without a suffix: what nothing else decides is `f64`, and a
// cast gives its type to the literal itself, which is then rounded once.

use std::fmt::Debug;

fn hidden() -> impl Debug {
    1.5
}

fn hidden_by_lets() -> impl Debug {
    let x = 2.0;
    let y = x;
    y
}

fn main() {
    println!("{:?} {:?}", hidden(), hidden_by_lets());
    let step = 0.25;
    let mut time = 0.0;
    let mut count = 0;
    while time < 1.0 {
        time += step;
        count += 1;
    }
    let _pair = (2.5, 1);
    let _array = [1.5, 2.5];
    println!("{count}");
    println!("{}", (1.000000178813934326171874999 as f32).to_bits());
    println!("{}", (-(1.000000178813934326171874999) as f32).to_bits());
}
