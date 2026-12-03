trait ReadValue: Sized {
    type Args<'a>;

    fn read(args: Self::Args<'_>) -> Self;
}

impl<Args: Clone, Left, Right> ReadValue for (Left, Right)
where
    Left: for<'a> ReadValue<Args<'a> = Args>,
    Right: for<'b> ReadValue<Args<'b> = Args>,
{
    type Args<'a> = Args;

    fn read(args: Self::Args<'_>) -> Self {
        (Left::read(args.clone()), Right::read(args))
    }
}

struct Length(u32);

impl ReadValue for Length {
    type Args<'a> = String;

    fn read(args: Self::Args<'_>) -> Self {
        Self(args.len() as u32)
    }
}

struct FirstByte(u8);

impl ReadValue for FirstByte {
    type Args<'a> = String;

    fn read(args: Self::Args<'_>) -> Self {
        Self(args.as_bytes()[0])
    }
}

fn main() {
    let (left, right) = <(Length, FirstByte)>::read(String::from("tuple"));
    assert_eq!(left.0, 5);
    assert_eq!(right.0, b't');
    println!("{} {}", left.0, right.0);
}
