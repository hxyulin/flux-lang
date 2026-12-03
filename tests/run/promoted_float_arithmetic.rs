struct Unit {
    suffixes: &'static [&'static str],
    scale: f64,
}

fn units() -> &'static [Unit] {
    &[
        Unit {
            suffixes: &["rad"],
            scale: 1.0,
        },
        Unit {
            suffixes: &["deg"],
            scale: std::f64::consts::PI / 180.0,
        },
    ]
}

fn single_precision() -> &'static f32 {
    &((1.25_f32 + 2.75) * 2.0 % 3.0)
}

fn main() {
    let degree = &units()[1];
    assert_eq!(degree.suffixes, &["deg"]);
    assert_eq!(degree.scale.to_bits(), 0x3f91_df46_a252_9d39);
    assert_eq!(*single_precision(), 2.0);
    println!("{} {:x}", degree.suffixes[0], degree.scale.to_bits());
}
