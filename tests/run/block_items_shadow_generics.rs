// An item declared or imported in a block hides the generic parameter of its
// name, in values, patterns and types.
#![allow(dead_code, non_snake_case)]

fn value<const N: usize>() -> usize {
    const N: usize = 3;
    let array: [u8; N] = [0; N];
    N * 10 + array.len()
}

fn pattern<const N: usize>(n: usize) -> bool {
    const N: usize = 3;
    matches!(n, N)
}

fn function<const N: usize>() -> i32 {
    fn N() -> i32 {
        8
    }
    N()
}

fn associated<T: Default>() -> i32 {
    struct T {
        field: i32,
    }
    impl T {
        fn new() -> T {
            T { field: 5 }
        }
    }
    let t: T = T::new();
    let T { field } = t;
    field
}

fn imported<T>(_: T) -> i32 {
    mod inner {
        pub enum T {
            A,
            B(i32),
        }
    }
    use inner::*;
    match T::B(6) {
        T::A => 0,
        T::B(x) => x,
    }
}

// The parameter is in scope again after the block.
fn restored<T: Clone, const N: usize>(value: &T) -> (T, usize) {
    let copy: T = {
        struct T(u8);
        const N: usize = 1;
        let first = |t: T| t.0 as usize;
        assert_eq!(first(T(1)), N);
        value.clone()
    };
    (copy, N)
}

fn main() {
    println!("{} {} {}", value::<7>(), pattern::<7>(3), pattern::<7>(7));
    println!("{} {} {}", function::<9>(), associated::<u8>(), imported(1));
    println!("{:?}", restored::<_, 4>(&"copy"));
}
