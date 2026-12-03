trait Param {}
trait Input {}

struct Local;
impl Param for Local {}

struct Event;
impl Input for Event {}

trait Schedule<Marker> {
    fn configure(self) -> u8;
}

struct WithInput;

impl<F, P: Param> Schedule<fn(P)> for F
where
    for<'a> &'a mut F: FnMut(P),
{
    fn configure(self) -> u8 {
        17
    }
}

impl<F, I: Input> Schedule<(WithInput, fn(I))> for F
where
    for<'a> &'a mut F: FnMut(I),
{
    fn configure(self) -> u8 {
        29
    }
}

fn accept<M>(system: impl Schedule<M>) -> u8 {
    system.configure()
}

fn local_system() -> impl FnMut(Local) {
    |_| {}
}

fn input_system() -> impl FnMut(Event) {
    |_| {}
}

fn main() {
    println!("{} {}", accept(local_system()), accept(input_system()));
}
