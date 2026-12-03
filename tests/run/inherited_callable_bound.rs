trait Transform: Fn(&u32) -> u32 + Copy {}

impl<T: Fn(&u32) -> u32 + Copy> Transform for T {}

fn apply<F: Transform>(transform: F) -> u32 {
    let first = 19;
    let second = 21;
    transform(&first) + transform(&second)
}

fn main() {
    println!("{}", apply(|value: &u32| *value + 1));
}
