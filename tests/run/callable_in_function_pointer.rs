trait Read {
    type Output;

    fn read(&mut self) -> Self::Output;
}

struct Count(u32);

impl Read for Count {
    type Output = u32;

    fn read(&mut self) -> u32 {
        self.0
    }
}

type Visitor<T> = fn(&mut dyn FnMut(&mut dyn Read<Output = T>));

fn from_count(callback: &mut dyn FnMut(&mut dyn Read<Output = u32>)) {
    callback(&mut Count(42));
}

fn main() {
    let mut output = 0;
    let visit: Visitor<u32> = from_count;
    visit(&mut |reader| output = reader.read());
    println!("{output}");
}
