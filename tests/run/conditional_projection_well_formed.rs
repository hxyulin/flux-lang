trait Message: Send + Sync + 'static {}

struct Messages<M: Message>(Vec<M>);
struct Mutable;

trait Component: Send + Sync + 'static {
    type Mutability;
}

trait Resource: Component {}

impl<M: Message> Component for Messages<M>
where
    Self: Send + Sync + 'static,
{
    type Mutability = Mutable;
}

impl<M: Message> Resource for Messages<M> where Self: Send + Sync + 'static {}

struct ResMut<'a, T: Resource<Mutability = Mutable>>(&'a mut T);

struct Writer<'a, M: Message> {
    messages: ResMut<'a, Messages<M>>,
}

struct Word(u32);
impl Message for Word {}

fn push<M: Message>(writer: Writer<'_, M>, message: M) {
    let ResMut(messages) = writer.messages;
    messages.0.push(message);
}

fn main() {
    let mut messages = Messages(Vec::new());
    let writer = Writer {
        messages: ResMut(&mut messages),
    };
    push(writer, Word(42));
    println!("{}", messages.0[0].0);
}
