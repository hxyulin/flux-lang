// The orphan rule comes before the overlap with an `impl` in `core`.

impl std::fmt::Binary for u8 {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

impl<T> Default for T {
    fn default() -> T {
        loop {}
    }
}

struct S;

impl Clone for S {
    fn clone(&self) -> S {
        S
    }
}

impl Clone for S {
    fn clone(&self) -> S {
        S
    }
}

fn main() {}
