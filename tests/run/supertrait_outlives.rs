trait Decode<'a>: 'a {
    type Error;

    fn decode(value: &'a u8) -> Result<Self, Self::Error>
    where
        Self: Sized;
}

trait Choice<'a>: Decode<'a> {}

impl<'a, T: Choice<'a>> Decode<'a> for Option<T> {
    type Error = T::Error;

    fn decode(value: &'a u8) -> Result<Self, Self::Error> {
        T::decode(value).map(Some)
    }
}

impl<'a> Decode<'a> for &'a u8 {
    type Error = ();

    fn decode(value: &'a u8) -> Result<Self, ()> {
        Ok(value)
    }
}

impl<'a> Choice<'a> for &'a u8 {}

fn main() {
    let value = 42;
    println!("{}", Option::<&u8>::decode(&value).unwrap().unwrap());
}
