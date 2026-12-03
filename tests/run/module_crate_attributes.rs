#[allow(unused_attributes)]
mod values {
    #![no_main]
    #![no_std]

    pub fn count() -> usize {
        let mut values = Vec::new();
        values.push(String::from("value"));
        values.len()
    }
}

fn main() {
    println!("{}", values::count());
}
