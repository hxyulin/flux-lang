trait Apply<Input, Extra> {
    fn apply(self, value: Input, extra: Extra) -> u8;
}

impl Apply<u8, &u8> for u8 {
    fn apply(self, value: u8, extra: &u8) -> u8 {
        self + value + *extra
    }
}

impl Apply<&u8, &u8> for u8 {
    fn apply(self, value: &u8, extra: &u8) -> u8 {
        self.apply(*value, &extra)
    }
}

fn main() {
    let extra = &2;
    println!("{}", 30u8.apply(&10, &extra));
}
