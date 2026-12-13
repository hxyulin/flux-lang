use std::any::TypeId;

fn apply<F: Fn(u32) -> u32 + 'static>(f: F) -> (u32, TypeId) {
    (f(3), TypeId::of::<F>())
}

fn other() -> (u32, TypeId) {
    apply(|x| x + 1)
}

fn main() {
    let (a, first) = apply(|x| x + 1);
    let (b, second) = apply(|x| x + 2);
    let (c, third) = other();
    println!("{a} {b} {c} {} {}", first == second, first == third);
}
