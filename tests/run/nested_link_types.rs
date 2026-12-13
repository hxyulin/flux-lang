mod left {
    pub struct Value(pub u32);
}

mod right {
    pub struct Value(pub u32);
}

trait Read {
    fn read(&self) -> u32;
}

impl Read for left::Value {
    fn read(&self) -> u32 {
        self.0 + 1
    }
}

impl Read for right::Value {
    fn read(&self) -> u32 {
        self.0 * 3
    }
}

struct Wrap<T>(T);

fn pair<T: Read, U: Read>(v: &Wrap<(Wrap<T>, Wrap<U>)>) -> u32 {
    v.0.0.0.read() * 100 + v.0.1.0.read()
}

fn main() {
    let a = Wrap(left::Value(7));
    let b = Wrap(right::Value(7));
    println!("{}", pair(&Wrap((a, b))));
    let c = Wrap(right::Value(7));
    let d = Wrap(left::Value(7));
    println!("{}", pair(&Wrap((c, d))));
}
