struct Input<'a>(&'a str);
struct ReadError;

trait Read<'a, E = ReadError>: Sized {
    fn read(input: Input<'a>) -> Self;
}

impl<'a, T, E> Read<'a, E> for T
where
    T: TryFrom<Input<'a>, Error = E>,
    E: From<ReadError>,
{
    fn read(input: Input<'a>) -> Self {
        match T::try_from(input) {
            Ok(value) => value,
            Err(_) => panic!("conversion failed"),
        }
    }
}

impl<'a> Read<'a> for Input<'a> {
    fn read(input: Input<'a>) -> Self {
        input
    }
}

trait Tagged {}

impl<'a, T: Read<'a> + Tagged> Read<'a> for Option<T> {
    fn read(input: Input<'a>) -> Self {
        Some(T::read(input))
    }
}

impl<'a> Read<'a> for Option<Input<'a>> {
    fn read(input: Input<'a>) -> Self {
        Some(input)
    }
}

struct Length(usize);
impl Tagged for Length {}

impl TryFrom<Input<'_>> for Length {
    type Error = ReadError;

    fn try_from(input: Input<'_>) -> Result<Self, ReadError> {
        Ok(Self(input.0.len()))
    }
}

fn main() {
    let input = <Input<'_> as Read<'_>>::read(Input("flux"));
    let wrapped = <Option<Input<'_>> as Read<'_>>::read(Input("rustc")).unwrap();
    let length = <Option<Length> as Read<'_>>::read(Input("compatibility")).unwrap();
    println!("{} {} {}", input.0, wrapped.0, length.0);
}
