trait Family {
    type Value<'a, 'b>;
}

struct Numbers;

impl Family for Numbers {
    type Value<'a, 'b> = u32;
}

fn unpack<'a, 'b, T: for<'x, 'y> Family<Value<'y, 'x> = u32>>(value: T::Value<'a, 'b>) -> u32 {
    value
}

trait TriggerFor<T> {}

trait Event: Sized {
    type Trigger<'a>: TriggerFor<Self>;
}

struct Global;
struct Ping;

impl Event for Ping {
    type Trigger<'a> = Global;
}

impl<E: for<'a> Event<Trigger<'a> = Self>> TriggerFor<E> for Global {}

fn check<T: TriggerFor<Ping>>(_: T) {}

fn main() {
    check(Global);
    println!("{}", unpack::<Numbers>(47));
}
