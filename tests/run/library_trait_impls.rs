// Trait impls of standard types: the `Debug` output of pattern iterators,
// `u8 | NonZero<u8>`, readers behind an `Arc`, seeking in a `Take` and
// `Rc::make_mut` of slices.
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::num::NonZero;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Debug)]
struct Fields<'a> {
    parts: std::str::Split<'a, char>,
}

fn strings() {
    println!("{:?}", Fields { parts: "a b".split(' ') });
    let mut words = "ü, b, c".split(", ");
    println!("{words:?}");
    words.next();
    println!("{words:?}");
    println!("{:?} {:?}", words.by_ref().count(), words);
    for needle in ["", "x", "abab", "abcabd", "aab"] {
        println!("{:?}", "xabcabd".matches(needle));
        println!("{:?}", "xabcabd".rsplit(needle));
    }
    let mut empty = "ab".match_indices("");
    while let Some(found) = empty.next() {
        println!("{found:?} {empty:?}");
    }
    let mut vowels = "education".matches(['a', 'e', 'i']);
    println!("{:?} {:?} {vowels:?}", vowels.next(), vowels.next_back());
    let mut digits = "a1b2".rmatch_indices(char::is_numeric);
    println!("{:?} {digits:?}", digits.next());
    println!("{:?}", "a-b_c".splitn(2, &['-', '_']));
    println!("{:?}", "a-b_c".rsplitn(2, &['-', '_'][..]));
    println!("{:?}", "a\nb".split_inclusive('\n'));
    println!("{:?} {:?}", "a;b;".split_terminator(';'), "a;".rsplit_terminator(&String::from(";")));
}

fn slices() {
    let even = |x: &i32| x % 2 == 0;
    let mut values = [1, 2, 3, 4, 5];
    let mut split = values.split(even);
    split.next();
    println!("{split:?}");
    println!("{:?} {:?}", values.splitn(2, even), values.rsplitn(3, even));
    println!("{:?} {:?}", values.rsplit(even), values.split_inclusive(even));
    println!("{:?}", values.split_mut(even));
    println!("{:?}", values.rsplit_mut(even));
    println!("{:?}", values.split_inclusive_mut(even));
    println!("{:?}", values.splitn_mut(2, even));
    println!("{:?}", values.rsplitn_mut(2, even));
}

fn files() -> std::io::Result<()> {
    let mut path = std::env::temp_dir();
    path.push(format!("flux-arc-file-{}", std::process::id()));
    let mut file = Arc::new(std::fs::File::options().read(true).write(true).create(true).open(&path)?);
    std::fs::remove_file(&path)?;
    let mut other = file.clone();
    file.write_all(b"hello world")?;
    other.seek(SeekFrom::Start(6))?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    println!("{text}");

    let mut source = Cursor::new(b"0123456789".to_vec());
    source.set_position(2);
    let mut part = source.take(5);
    let mut buffer = [0; 2];
    part.read_exact(&mut buffer)?;
    println!("{buffer:?} {}", part.stream_position()?);
    println!("{:?}", part.seek(SeekFrom::End(-1))?);
    part.read_to_string(&mut text)?;
    println!("{text} {}", part.limit());
    println!("{:?}", part.seek(SeekFrom::Start(6)).map_err(|e| e.kind()));
    println!("{:?}", part.seek(SeekFrom::Current(-6)).map_err(|e| e.kind()));
    part.seek_relative(-4)?;
    text.clear();
    part.read_to_string(&mut text)?;
    println!("{text}");
    part.set_limit(1);
    println!("{:?} {:?}", part.stream_position()?, part.rewind());
    Ok(())
}

#[derive(Debug)]
struct Noisy(u8);
impl Clone for Noisy {
    fn clone(&self) -> Noisy {
        println!("clone {}", self.0);
        Noisy(self.0)
    }
}
impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn main() {
    strings();
    slices();
    files().unwrap();
    println!("{:?} {:?}", 4u8 | NonZero::new(3u8).unwrap(), 0i64 | NonZero::new(-1i64).unwrap());

    let mut values: Rc<[Noisy]> = Rc::from(vec![Noisy(1), Noisy(2)]);
    Rc::make_mut(&mut values)[0].0 = 3;
    let shared = values.clone();
    Rc::make_mut(&mut values)[1].0 = 4;
    println!("{shared:?} {values:?}");
    let weak = Rc::downgrade(&values);
    Rc::make_mut(&mut values)[0].0 = 5;
    println!("{:?} {values:?}", weak.upgrade().is_none());
    let mut number = Rc::new(1);
    let weak = Rc::downgrade(&number);
    *Rc::make_mut(&mut number) += 1;
    println!("{number} {:?}", weak.upgrade());
    let mut units: Rc<[()]> = Rc::from([(), ()]);
    let weak = Rc::downgrade(&units);
    println!("{} {:?}", Rc::make_mut(&mut units).len(), weak.upgrade());
}
