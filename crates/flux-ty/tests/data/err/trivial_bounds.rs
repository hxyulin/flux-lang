// Bounds without parameters must hold where they are written.

trait Tr {
    type Out;
}

impl Tr for u8 {
    type Out = u16;
}

struct S
where
    u8: Tr<Out = u32>;

trait Needs
where
    u16: Tr,
{
}

fn f()
where
    u8: Tr<Out = u32>,
{
}

fn fine()
where
    u8: Tr<Out = u16>,
{
}

fn main() {}
