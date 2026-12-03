use std::marker::PhantomData;

trait Event: 'static {
    type Trigger<'a>;
}

trait Pattern: 'static {
    type Event: Event;
}

struct Add<T>(PhantomData<T>);
struct Added;
struct Trigger<'a>(&'a u8);

impl Event for Added {
    type Trigger<'a> = Trigger<'a>;
}

impl<T: 'static> Pattern for Add<T> {
    type Event = Added;
}

struct ObserverInput<'world, 'trigger, E: Pattern> {
    trigger: &'world mut <E::Event as Event>::Trigger<'trigger>,
}

trait Input {
    fn tag() -> u8;
}

impl<T: 'static> Input for T {
    fn tag() -> u8 {
        42
    }
}

trait Adapt {
    type Arg: Input;
}

struct Observer<T>(PhantomData<T>);

impl<T: 'static> Adapt for Observer<T> {
    type Arg = ObserverInput<'static, 'static, Add<T>>;
}

fn require<T: Adapt>() -> u8 {
    T::Arg::tag()
}

fn main() {
    println!("{}", require::<Observer<u8>>());
}
