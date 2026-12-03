use std::rc::Rc;

trait Mode: Sealed {}

trait Sealed: Sized {
    type Handle<T>;

    fn read(ptr: &Self::Handle<State<Self>>) -> u32
    where
        Self: Mode;
}

struct State<M: Mode>(M, u32);
struct Local;

impl Mode for Local {}

impl Sealed for Local {
    type Handle<T> = Rc<T>;

    fn read(ptr: &Rc<State<Self>>) -> u32 {
        ptr.1
    }
}

fn main() {
    println!("{}", Local::read(&Rc::new(State(Local, 17))));
}
