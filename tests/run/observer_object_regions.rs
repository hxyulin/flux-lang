trait Event: Sized + 'static {
    type Trigger<'a>: Trigger<Self>;
}

trait Trigger<E: Event> {}

trait Pattern: 'static {
    type Event: Event;
}

type TriggerOf<'a, E> = <<E as Pattern>::Event as Event>::Trigger<'a>;

struct On<'a, 'b, E: Pattern>(&'a mut TriggerOf<'b, E>);

trait Input {
    type Inner<'a>;
}

impl<E: Pattern> Input for On<'_, '_, E> {
    type Inner<'a> = On<'a, 'a, E>;
}

trait System: 'static {
    type In: Input;
    fn run(&mut self, input: <Self::In as Input>::Inner<'_>);
}

trait Observer<E: Pattern>: System<In = On<'static, 'static, E>> {}

fn run<'a, E: Pattern, S: Observer<E>>(observer: &mut S, input: On<'a, 'a, E>) {
    let observer: &mut dyn Observer<E> = observer;
    observer.run(input);
}

struct Counter;

impl Event for Counter {
    type Trigger<'a> = u32;
}

impl Trigger<Counter> for u32 {}

impl Pattern for Counter {
    type Event = Self;
}

impl System for Counter {
    type In = On<'static, 'static, Counter>;

    fn run(&mut self, input: On<'_, '_, Counter>) {
        *input.0 += 6;
    }
}

impl Observer<Counter> for Counter {}

fn main() {
    let mut event = 3;
    run(&mut Counter, On(&mut event));
    println!("{}", event);
}
