pub fn specialized_closure_sum(offset: u32) -> u32 {
    static VALUES: [u32; 3] = [1, 3, 7];
    let values = VALUES.iter().map(|value| value * 2).collect::<Vec<_>>();
    let sum: Box<dyn Fn() -> u32> = Box::new(move || values.iter().sum());
    sum() + offset
}

#[allow(dead_code)]
fn main() {
    println!("{}", specialized_closure_sum(3));
}
