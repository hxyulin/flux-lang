trait Source {
    fn value(&self) -> u32;
}
trait Fused: Source {}
struct Join<C>(C);

impl<C, S> Source for Join<C>
where
    for<'a> &'a mut C: IntoIterator<Item = &'a mut S>,
{
    fn value(&self) -> u32 { 42 }
}

impl<C, S> Fused for Join<C>
where
    for<'a> &'a mut C: IntoIterator<Item = &'a mut S>,
    for<'a> &'a C: IntoIterator<Item = &'a S>,
{}

fn value<T: Fused>(value: T) -> u32 { value.value() }

fn main() {
    println!("{}", value(Join([0u8])));
}
