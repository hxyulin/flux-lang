fn sum(values: &[f32]) -> f32 {
    let mut acc = 0.0;
    values.iter().for_each(|value| acc += value);
    acc
}

fn main() {
    let result = sum(&[1.25, 3.5, -0.5]);
    assert_eq!(result, 4.25);
    println!("{result}");
}
