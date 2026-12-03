type Update = fn(&mut u32, u32);

fn add(value: &mut u32, rhs: u32) {
    *value += rhs;
}

fn multiply(value: &mut u32, rhs: u32) {
    *value *= rhs;
}

static IMMUTABLE: [Update; 1] = [add];

fn update() -> Update {
    static mut ACTIVE: Update = multiply;
    // SAFETY: The program only accesses ACTIVE from the main thread.
    unsafe {
        let previous = ACTIVE;
        ACTIVE = add;
        previous
    }
}

fn main() {
    let mut value = 2;
    update()(&mut value, 4);
    update()(&mut value, 3);
    IMMUTABLE[0](&mut value, 5);
    assert_eq!(value, 16);
    println!("{value}");
}
