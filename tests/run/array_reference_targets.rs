fn dotted() -> String {
    String::from("7.11")
}

fn main() {
    let owned = String::from("alpha");
    let version = [&owned, &dotted(), "stable", &owned].join("_");
    let names = ["stable", &owned].join("_");
    let boxed = Box::new(String::from("release"));
    let levels: usize = [&boxed, &owned].iter().map(|name| name.len()).sum();
    let mut a = 17;
    let b = 23;
    let values = [&mut a, &b];
    println!("{version} {names} {levels} {}", values[0] + values[1]);
}
