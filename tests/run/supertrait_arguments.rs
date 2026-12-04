// A trait can be a supertrait twice, with other arguments each time.
trait Convert<T> {
    fn convert(&self) -> T;
}

trait Base<T>: Convert<T> {
    fn base(&self) -> T {
        self.convert()
    }
}

trait Both: Convert<u8> + Base<String> + Base<u8> {}

struct S;

impl Convert<u8> for S {
    fn convert(&self) -> u8 {
        8
    }
}

impl Convert<String> for S {
    fn convert(&self) -> String {
        "text".to_string()
    }
}

impl Base<u8> for S {}
impl Base<String> for S {}
impl Both for S {}

fn main() {
    let both: &dyn Both = &S;
    let number: u8 = both.convert();
    let text: String = both.convert();
    println!("{number} {text}");
    let number: u8 = both.base();
    let text: String = both.base();
    println!("{number} {text}");
}
