trait ParseError<Item> {
    type StreamError;
}

trait Stream {
    type Item;
    type Error: ParseError<Self::Item>;

    fn read(&mut self) -> Result<Self::Item, ErrorOf<Self>>;
}

type ErrorOf<S> = <<S as Stream>::Error as ParseError<<S as Stream>::Item>>::StreamError;

impl<S: Stream + ?Sized> Stream for &mut S {
    type Item = S::Item;
    type Error = S::Error;

    fn read(&mut self) -> Result<Self::Item, ErrorOf<Self>> {
        (**self).read()
    }
}

struct Error;

impl ParseError<u32> for Error {
    type StreamError = ();
}

struct Count(u32);

impl Stream for Count {
    type Item = u32;
    type Error = Error;

    fn read(&mut self) -> Result<u32, ()> {
        Ok(self.0)
    }
}

fn main() {
    let mut count = Count(42);
    let mut stream = &mut count;
    println!("{}", <&mut Count as Stream>::read(&mut stream).unwrap());
}
