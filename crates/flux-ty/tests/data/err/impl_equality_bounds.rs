// A blanket `impl` whose equality bound is refuted does not apply.

trait Tr {}

impl<T: Iterator<Item = u8>> Tr for T {}

struct Wrapper<T: Tr>(T);

fn field(_x: Wrapper<std::vec::IntoIter<u16>>) {}

fn main() {}
