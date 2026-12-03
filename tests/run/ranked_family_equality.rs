use std::marker::PhantomData;

trait Family {
    type Value<'a>;
}

struct Borrowed;
impl Family for Borrowed {
    type Value<'a> = &'a u32;
}

fn unpack<'input, T>(value: T::Value<'input>) -> &'input u32
where
    T: for<'a> Family<Value<'a> = &'a u32>,
{
    value
}

fn unpack_fixed<'input, T>(value: T::Value<'input>) -> &'input u32
where
    T: Family<Value<'input> = &'input u32>,
{
    value
}

trait Event: Sized {
    type Trigger<'a>: Run<Self>;
}
trait Run<E: Event>: Sized {
    fn run(trigger: E::Trigger<'_>) -> usize;
}
struct Hook<E>(PhantomData<E>);

impl<E: for<'a> Event<Trigger<'a> = Self>> Run<E> for Hook<E> {
    fn run(trigger: E::Trigger<'_>) -> usize {
        let _: Self = trigger;
        9
    }
}

struct UserEvent;
impl Event for UserEvent {
    type Trigger<'a> = Hook<Self>;
}

trait Source {
    type Output;
}

impl Source for () {
    type Output = u32;
}

struct Independent;
impl Family for Independent {
    type Value<'a> = u32;
}

fn transfer<A: Source, B>(value: A::Output) -> B::Value<'static>
where
    B: for<'a> Family<Value<'a> = A::Output>,
{
    value
}

fn main() {
    let value = 47;
    println!("{} {}", unpack::<Borrowed>(&value), Hook::<UserEvent>::run(Hook(PhantomData)));
    println!("{}", unpack_fixed::<Borrowed>(&value));
    println!("{}", transfer::<(), Independent>(23));
}
