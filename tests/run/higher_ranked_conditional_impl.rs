trait Manual: Sized {}

struct Reader(u32);

impl Unpin for Reader where for<'a> [()]: Manual {}

fn main() {
    let reader = Box::pin(Reader(42));
    println!("{}", reader.0);
}
