// `static_mut_refs` is an error by default in edition 2024, at the level its
// scope sets.

static mut COUNTER: [u32; 2] = [7; 2];
static mut POINT: Point = Point { x: 1 };

struct Point {
    x: u32,
}

impl Point {
    fn x(&self) -> u32 {
        self.x
    }
}

#[allow(static_mut_refs)]
fn allowed() -> u32 {
    unsafe {
        println!("{}", POINT.x);
        let counter = &COUNTER;
        counter[0] + POINT.x() + COUNTER.iter().sum::<u32>()
    }
}

#[expect(static_mut_refs)]
fn expected() -> u32 {
    unsafe {
        let counter = &mut COUNTER;
        counter[0] += 1;
        counter[0]
    }
}

fn main() {
    println!("{} {}", allowed(), expected());
    #[allow(static_mut_refs)]
    let point = unsafe { &POINT };
    println!("{}", point.x);
}
