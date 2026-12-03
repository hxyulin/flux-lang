struct Record {
    amount: u32,
    label: String,
    unused: bool,
}

fn main() {
    let mut values = [0, 0];
    let mut index = 0;
    let label;
    Record {
        amount: values[index],
        label,
        ..
    } = {
        assert_eq!(index, 0);
        index = 1;
        Record {
            amount: 42,
            label: String::from("assigned"),
            unused: true,
        }
    };
    assert_eq!(values, [0, 42]);
    println!("{} {label}", values[1]);
}
