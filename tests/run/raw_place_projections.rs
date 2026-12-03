struct Record {
    value: u32,
}

fn identity(record: &mut Record) -> &mut Record {
    record
}

fn main() {
    let mut record = Record { value: 2 };
    let field = &raw mut identity(&mut record).value;
    // SAFETY: The raw pointer came from the live, exclusively borrowed record.
    unsafe { *field = 17 };

    let element = &raw const (&[29u32, 31])[0];
    // SAFETY: The constant data stays alive while the pointer is read.
    let value = unsafe { *element };
    println!("{} {}", record.value, value);

    let temporary_allocation = &raw const Box::new(Record { value: 7 }).value;
    assert!(!temporary_allocation.is_null());
}
