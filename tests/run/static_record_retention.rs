trait Number: Sync {
    fn number(&self) -> u32;
}

struct Base(u32);
impl Number for Base {
    fn number(&self) -> u32 {
        self.0
    }
}

static BASE: Base = Base(17);
static CODES: &[u32] = &[19, 11];

struct Entry {
    base: &'static dyn Number,
    codes: &'static [u32],
    multiplier: u32,
}

enum Table {
    Entry(&'static Entry),
}

const fn factor() -> u32 {
    1
}

static TABLE: Table = Table::Entry(&Entry {
    base: &BASE,
    codes: CODES,
    multiplier: factor(),
});

fn main() {
    let Table::Entry(entry) = TABLE;
    println!("{}", entry.base.number() + (entry.codes[0] + entry.codes[1]) * entry.multiplier);
}
