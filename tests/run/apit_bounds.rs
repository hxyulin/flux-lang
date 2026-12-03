fn first<I: Iterator<Item = impl AsRef<[u8]>>>(mut input: I) -> u8 {
    input.next().unwrap().as_ref()[0]
}

struct Number(u8);

impl AsRef<u8> for Number {
    fn as_ref(&self) -> &u8 {
        &self.0
    }
}

fn argument<I: AsRef<impl Copy>>(_: I) -> u8 {
    7
}

fn nested<I: Iterator<Item = Vec<impl Copy>>>(mut input: I) -> usize {
    input.next().unwrap().len()
}

fn main() {
    let first = first::<_>([b"47"].into_iter());
    let argument = argument::<_>(Number(7));
    let nested = nested::<_>([vec![3u8, 5u8]].into_iter());
    println!("{first} {argument} {nested}");
}
