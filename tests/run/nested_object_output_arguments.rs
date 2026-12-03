trait Read {
    type Output;
    fn read(&self) -> Self::Output;
}

struct Number<T>(T);
impl<T: Copy> Read for Number<T> {
    type Output = T;
    fn read(&self) -> T { self.0 }
}

trait Execute<T> {
    type Output;
    fn execute(&self, value: T) -> Self::Output;
}
type Input<'a, T> = Box<dyn Read<Output = T> + Send + 'a>;

struct Reader;
impl<'a, T> Execute<Input<'a, T>> for Reader {
    type Output = T;
    fn execute(&self, value: Input<'a, T>) -> T { value.read() }
}

fn invoke<'a, T>(reader: &dyn Execute<Input<'a, T>, Output = T>, value: Input<'a, T>) -> T {
    reader.execute(value)
}

fn read_number(value: &u32) -> &u32 {
    invoke(&Reader, Box::new(Number(value)))
}

fn main() {
    let value = 42;
    println!("{}", read_number(&value));
}
