fn duplicate<T: Copy>(value: T) -> (T, T) {
    (value, value)
}

fn main() {
    let tuple = (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, String::from("tail"), 13, 14);
    let cloned = tuple.clone();
    println!("{} {} {}", tuple.12, cloned.12, cloned.14);

    let (first, second) = duplicate((0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15));
    println!("{} {}", first.12, second.15);
}
