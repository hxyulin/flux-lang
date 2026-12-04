// A generic associated type's own arguments must match the trait's.

trait Family {
    type Out<T>;
}

trait Tr {
    fn take<F: Family>(x: F::Out<u8>) -> u64;
    fn give<F: Family>() -> F::Out<u64>;
    fn same<F: Family>(x: F::Out<u8>) -> F::Out<u64>;
}

struct S;

impl Tr for S {
    fn take<F: Family>(x: F::Out<u64>) -> u64 {
        loop {}
    }

    fn give<F: Family>() -> F::Out<i64> {
        loop {}
    }

    fn same<F: Family>(x: F::Out<u8>) -> F::Out<u64> {
        loop {}
    }
}

fn main() {}
