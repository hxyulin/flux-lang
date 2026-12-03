struct Source(u32);
struct RawError(u32);
struct Error(u32);

impl From<RawError> for Error {
    fn from(error: RawError) -> Self {
        Self(error.0)
    }
}

trait Target<'a> {
    type Item: TryFrom<Source, Error: Into<Error>>;

    fn make(input: &'a str) -> Result<Self::Item, Error>;
}

struct Parsed;

impl TryFrom<Source> for Parsed {
    type Error = RawError;

    fn try_from(input: Source) -> Result<Self, RawError> {
        Err(RawError(input.0))
    }
}

impl<'a> Target<'a> for () {
    type Item = Parsed;

    fn make(input: &'a str) -> Result<Self::Item, Error> {
        convert::<Self>(Source(input.len() as u32 + 40))
    }
}

fn convert<'a, T: Target<'a>>(source: Source) -> Result<T::Item, Error> {
    match T::Item::try_from(source) {
        Ok(item) => Ok(item),
        Err(error) => Err(error.into()),
    }
}

fn main() {
    if let Err(error) = <() as Target<'_>>::make("42") {
        println!("{}", error.0);
    }
}
