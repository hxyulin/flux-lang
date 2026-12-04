// Proving the bound needs the same bound of a larger type, without end.

trait Tr {
    type Out;
}

struct W<T>(T);

impl<T> Tr for W<T>
where
    <W<W<T>> as Tr>::Out: Copy,
{
    type Out = u8;
}

fn main() {}
