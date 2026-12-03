use std::{error::Error, fmt};

#[derive(Debug)]
struct Input(u32);

#[derive(Debug)]
struct Message(Input);

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "message {}", self.0.0)
    }
}

impl Error for Message {}

impl From<Input> for Box<dyn Error> {
    fn from(input: Input) -> Self {
        Box::from(Message(input))
    }
}

fn main() {
    let error: Box<dyn Error> = Input(42).into();
    assert!(error.is::<Message>());
    println!("{error}");
    let array: Box<[u32]> = Box::from([7, 11]);
    println!("{array:?}");
}
