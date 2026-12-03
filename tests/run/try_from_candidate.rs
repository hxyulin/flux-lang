struct DefaultError;
struct Bytes<'a>(&'a [u8]);
trait Decode<'a, E = DefaultError>: Sized {
    fn decode(bytes: &'a [u8]) -> Result<Self, E>;
}
impl<'a, T, E> Decode<'a, E> for T
where
    T: TryFrom<Bytes<'a>, Error = E>,
    E: From<DefaultError>,
{
    fn decode(bytes: &'a [u8]) -> Result<Self, E> {
        T::try_from(Bytes(bytes))
    }
}
impl<'a> Decode<'a> for Bytes<'a> {
    fn decode(bytes: &'a [u8]) -> Result<Self, DefaultError> {
        Ok(Bytes(bytes))
    }
}
fn parse(bytes: &[u8]) -> Result<u8, ()> {
    let bytes = Bytes::decode(bytes).map_err(|_| ())?;
    Ok(bytes.0[0])
}
fn main() {
    println!("{:?}", parse(&[42]));
}
