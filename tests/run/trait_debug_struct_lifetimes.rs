use std::fmt::{self, Debug, DebugStruct, Formatter};

trait OptionalField<'a, 'b> {
    fn field_some<T: Debug>(&mut self, name: &str, value: &Option<T>) -> &mut DebugStruct<'a, 'b>;
}

impl<'a, 'b> OptionalField<'a, 'b> for DebugStruct<'a, 'b> {
    fn field_some<T: Debug>(&mut self, name: &str, value: &Option<T>) -> &mut DebugStruct<'a, 'b> {
        match value {
            Some(value) => self.field(name, value),
            None => self,
        }
    }
}

struct Entry;
impl Debug for Entry {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field_some("value", &Some(3))
            .field_some::<u8>("empty", &None)
            .finish()
    }
}

fn main() {
    println!("{Entry:?}");
}
