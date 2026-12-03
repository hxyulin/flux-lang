mod values {
    pub struct Wrapped<T>(pub T);
}

fn unwrap<T>(value: values::<>::Wrapped<T<>>) -> T::<> {
    value.0
}

fn increment(value: u32<>) -> u32::<> {
    value + 1
}

fn main() {
    let answer = increment(unwrap(values::Wrapped(41)));
    assert_eq!(answer, 42);
    println!("{answer}");
}
