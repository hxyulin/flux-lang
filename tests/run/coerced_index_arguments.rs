use std::collections::BTreeMap;
use std::ops::Index;

struct Text;
impl Index<&str> for Text {
    type Output = u8;
    fn index(&self, key: &str) -> &u8 {
        if key == "seven" { &7 } else { &0 }
    }
}

struct Exact;
impl Index<&u8> for Exact {
    type Output = u8;
    fn index(&self, _: &u8) -> &u8 {
        &7
    }
}
impl Index<&&u8> for Exact {
    type Output = u8;
    fn index(&self, _: &&u8) -> &u8 {
        &47
    }
}

fn lookup<K: Ord>(map: &BTreeMap<K, u8>, key: &K) -> u8 {
    map[&key]
}

fn main() {
    let text = String::from("seven");
    let map = BTreeMap::from([(37, 47)]);
    println!("{} {} {}", Text[&text], lookup(&map, &37), Exact[&&0]);
}
