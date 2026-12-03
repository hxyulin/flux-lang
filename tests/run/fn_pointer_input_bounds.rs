static VALUE: u32 = 42;
static DEFAULT: &u32 = &VALUE;

struct RegionPair<'long, 'short>(&'short &'long u32);

impl<'long, 'short> RegionPair<'long, 'short> {
    fn inherit(mut self, source: &Self) -> Self {
        self.0 = source.0;
        self
    }
}

type Factory = for<'long, 'short> fn(&RegionPair<'long, 'short>) -> RegionPair<'long, 'short>;

fn blank() -> RegionPair<'static, 'static> {
    RegionPair(&DEFAULT)
}

fn read<'a, 'b>(value: &'a &'b u32) -> &'b u32 {
    *value
}

fn shorten_fixed<'a, 'b>(read: fn(&'a &'b u32) -> &'b u32) -> fn(&'a &'b u32) -> &'a u32 {
    read
}

fn shorten_static(
    read: for<'a> fn(&'a &'static u32) -> &'static u32,
) -> for<'a> fn(&'a &'static u32) -> &'a u32 {
    read
}

fn nested<'a, 'b>(callback: fn(fn(&'a &'b u32) -> u32) -> u32, value: &'b u32) -> (&'a u32, u32) {
    (value, callback(|inner| **inner + 1))
}

fn main() {
    let local = 7;
    let local_ref = &local;
    let fixed_ref = &VALUE;
    let factory = (|pair| blank().inherit(pair)) as Factory;
    let output = factory(&RegionPair(&local_ref));
    let (shortened, reported) = nested(|invoke| invoke(&&7), &local);
    println!(
        "{} {} {} {shortened} {reported}",
        shorten_fixed(read)(&local_ref),
        shorten_static(read)(&fixed_ref),
        *output.0
    );
}
