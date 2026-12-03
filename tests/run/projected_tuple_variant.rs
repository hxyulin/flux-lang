trait Convert {
    type Error;
    fn convert(&self, source: Result<u8, u16>) -> Result<u8, Self::Error>;
}
#[derive(Debug)]
enum Failure<T> {
    Payload(T),
}
struct Converter;
impl Convert for Converter {
    type Error = Failure<u16>;
    fn convert(&self, source: Result<u8, u16>) -> Result<u8, Self::Error> {
        source.map_err(Self::Error::Payload)
    }
}
trait Identity {
    type Name;
}
struct Family;
impl Identity for Family {
    type Name = Failure<u32>;
}
fn explicit() -> fn(u32) -> Failure<u32> {
    <Family as Identity>::Name::Payload
}
fn main() {
    println!(
        "{:?} {:?} {:?}",
        Converter.convert(Ok(7)),
        Converter.convert(Err(47)),
        explicit()(25)
    );
}
