enum Entry<'a> {
    Byte(u8),
    Named { value: u8 },
    Borrowed(&'a [Entry<'a>]),
    Owned(Vec<Entry<'a>>),
}

struct Format<'a> {
    entry: Entry<'a>,
    total: u8,
}

impl<'a> Entry<'a> {
    const fn into_format(self) -> Format<'a> {
        Format {
            total: self.total(),
            entry: self,
        }
    }

    const fn total(&self) -> u8 {
        match self {
            Self::Byte(value) | Self::Named { value } => *value,
            Self::Borrowed(entries) => {
                let mut total = 0;
                let mut index = 0;
                while index < entries.len() {
                    total += entries[index].total();
                    index += 1;
                }
                total
            }
            Self::Owned(_) => 0,
        }
    }
}

const fn byte() -> u8 {
    19
}

const fn named_value() -> u8 {
    23
}

const FORMAT: Format<'static> = Entry::Borrowed(&[
    Entry::Byte(byte()),
    Entry::Borrowed(&[Entry::Named {
        value: named_value(),
    }]),
])
.into_format();

fn main() {
    let Entry::Borrowed(entries) = FORMAT.entry else {
        panic!("expected a borrowed format");
    };
    let [Entry::Byte(byte), Entry::Borrowed(children)] = entries else {
        panic!("expected two fields");
    };
    let [Entry::Named { value }] = *children else {
        panic!("expected one nested field");
    };
    assert_eq!(byte + value, FORMAT.total);
    println!("{}", FORMAT.total);
}
