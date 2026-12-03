const _: () = core::hint::cold_path();

fn apply<'a, F>(input: &'a u32, f: F) -> u32
where
    for<'call> F: FnOnce(&'call u32) -> u32 + Send + 'a,
{
    f(input)
}

fn main() {
    let x = 29;
    let offset = 18;
    println!("{}", apply(&x, |value| value + offset));
}
