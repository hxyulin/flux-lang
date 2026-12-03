struct Owner<'a>(&'a str);

impl<'a> Owner<'a> {
    fn choose(&self) -> Option<&'a str> {
        let pick = || -> Option<&'a str> { Some(self.0) };
        pick()
    }
}

fn choose<'a>(value: &'a str) -> Option<&'a str> {
    let pick = || -> Option<&'a str> { Some(value) };
    pick()
}

fn main() {
    let seven = String::from("7");
    let forty = String::from("40");
    println!(
        "{} {}",
        Owner(&forty).choose().unwrap(),
        choose(&seven).unwrap()
    );
}
