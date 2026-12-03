struct DefaultMode;
trait Build<State, Mode = DefaultMode>: Sized {
    type Error;
    fn build() -> Self;
}

impl Build<()> for u8 {
    type Error = u16;
    fn build() -> Self {
        7
    }
}

impl<S, T> Build<S> for Result<T, T::Error>
where
    T: Build<S>,
{
    type Error = ();
    fn build() -> Self {
        Ok(T::build())
    }
}

fn main() {
    println!("{:?}", <Result<u8, u16> as Build<()>>::build());
}
