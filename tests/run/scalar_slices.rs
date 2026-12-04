// Slices of integers, `bool`s and `char`s are compared, searched and filled
// by their bytes; other elements by their own `PartialEq`, `Ord` and `Clone`.
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
struct Rounded(u8);
impl PartialEq for Rounded {
    fn eq(&self, other: &Rounded) -> bool {
        self.0 / 10 == other.0 / 10
    }
}
impl PartialOrd for Rounded {
    fn partial_cmp(&self, other: &Rounded) -> Option<Ordering> {
        (other.0 / 10).partial_cmp(&(self.0 / 10))
    }
}

struct Loud(u8);
impl Clone for Loud {
    fn clone(&self) -> Loud {
        println!("clone {}", self.0);
        Loud(self.0 + 1)
    }
}

fn filled<T: Clone + PartialEq + std::fmt::Debug + Copy>(before: T, value: T) {
    let mut values = [before; 9];
    values[1..8].fill(value);
    let vec = vec![value; 3];
    println!("{values:?} {vec:?} {}", values[1..4] == vec[..]);
}

fn main() {
    let words = ["", "a", "ab", "abc", "abcdefgh", "abcdefgi", "abcdefgh\0", "é", "z", "\u{7f}"];
    for a in words {
        println!("{:?}", words.map(|b| (a.cmp(b) as i8, a == b, a.as_bytes() < b.as_bytes())));
    }
    println!("{:?} {:?}", [-1i8, 2].cmp(&[1, 0]), [false, true][..].partial_cmp(&[true]));
    println!("{:?} {:?}", [1u16, 256].cmp(&[1, 2]), [i32::MIN] < [0]);
    println!("{:?}", ['a', 'ß'] == ['a', 'ß'] && ['a'] != ['ß'] && [1u128 << 90] != [0]);
    println!("{:?}", [0.0f32] == [-0.0] && [f64::NAN] != [f64::NAN]);
    println!("{:?} {:?}", [Rounded(1)] == [Rounded(2)], [Rounded(1)] < [Rounded(12)]);
    println!("{:?} {:?}", [(); 3] == [(); 3], [[1u8, 2], [3, 4]] == [[1, 2], [3, 5]]);
    println!("{:?}", String::from("x") == *"x" && vec![1u8] == b"\x01");

    for len in 0..20 {
        for at in 0..len {
            let mut bytes = vec![1u8; len];
            bytes[at] = 0;
            assert!(bytes.contains(&0) && !bytes.contains(&2) && !bytes[..at].contains(&0));
            let signed: Vec<i8> = bytes.iter().map(|b| -(*b as i8)).collect();
            assert!(signed.contains(&0) && !signed.contains(&1));
        }
    }
    println!("{} {}", [true].contains(&false), [Rounded(5)].contains(&Rounded(9)));

    filled(1u8, 255);
    filled(1i8, -1);
    filled(false, true);
    filled(1i16, 0x0101);
    filled(7u32, 0);
    filled(7u64, u64::MAX - 1);
    filled(1i128, -3);
    filled('a', 'é');
    filled(1.0, -0.0);
    filled([1u8, 2], [0, 0]);
    let mut loud = [Loud(9), Loud(9), Loud(9)];
    loud.fill(Loud(1));
    println!("{:?}", loud.map(|l| l.0));
    println!("{:?}", vec![Loud(5); 2].iter().map(|l| l.0).collect::<Vec<_>>());
    println!("{}", vec![0u64; 1 << 20].iter().sum::<u64>() + vec![(); 1 << 20].len() as u64);
}
