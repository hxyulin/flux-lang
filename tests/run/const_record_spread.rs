struct Counter(u32);

impl Drop for Counter {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

struct Entry {
    counter: Option<Counter>,
    count: u32,
}

impl Entry {
    const EMPTY: Self = Self {
        counter: None,
        count: 17,
    };

    const fn new(value: u32) -> Self {
        Self {
            counter: Some(Counter(value)),
            ..Self::EMPTY
        }
    }
}

fn main() {
    const DEFAULT: Entry = Entry::new(23);
    let entry = DEFAULT;
    println!("count {}", entry.count);
    drop(entry);
}
