fn first<const N: usize>(values: [i32; N]) -> i32 {
    let values: [i32; _] = values;
    values[0]
}

fn main() {
    let values: [_; _] = [20, 30];
    let borrowed: &[[i32; _]; _] = &[[11, 12], [13, 14]];
    let deferred: [i32; _];
    deferred = [7, 8, 9];
    let repeated: [i32; _] = [4; _];
    assert_eq!(repeated, [4; 3]);
    println!("{}", first(values) + borrowed[0][0] + deferred[0] + repeated[2]);
}
