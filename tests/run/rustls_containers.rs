struct Hold(u32);
impl Drop for Hold {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

struct Record<'a> {
    one: &'a Hold,
    pair: (&'a Hold, &'a Hold),
}

fn make(value: u32) -> Hold {
    Hold(value)
}

fn main() {
    let first: Vec<_> = [7u8, 13].into_iter().collect();
    let second: &[u8] = &[19, 29];
    let bytes = [&first, second].concat();
    assert_eq!(bytes, [7, 13, 19, 29]);
    {
        let values = &[&make(1), &make(2)];
        let record = &Record {
            one: &make(3),
            pair: (&make(4), &make(5)),
        };
        println!("{}", values[0].0 + values[1].0 + record.one.0 + record.pair.0.0 + record.pair.1.0);
    }
}
