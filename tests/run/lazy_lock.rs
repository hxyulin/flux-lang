use std::cell::Cell;
use std::sync::LazyLock;

fn main() {
    let calls = Cell::new(0);
    let mut value = LazyLock::new(|| {
        calls.set(calls.get() + 1);
        39
    });
    assert!(LazyLock::get(&value).is_none());
    assert!(LazyLock::get_mut(&mut value).is_none());
    println!("{value:?}");

    *LazyLock::force_mut(&mut value) += 1;
    *value += 1;
    *LazyLock::get_mut(&mut value).unwrap() += 1;
    assert_eq!(LazyLock::get(&value), Some(&42));
    assert_eq!(calls.get(), 1);
    println!("{value:?}");

    let mut from_value = LazyLock::<u64, ()>::from(11);
    *LazyLock::get_mut(&mut from_value).unwrap() += 1;
    println!("{from_value:?}");
}
