// An index argument coerces only to the index type of the one impl there is.

use core::ops::{Deref, Index};

struct Text(u8);

impl Deref for Text {
    type Target = u8;
    fn deref(&self) -> &u8 {
        &self.0
    }
}

struct Two;

impl Index<&u8> for Two {
    type Output = u32;
    fn index(&self, _: &u8) -> &u32 {
        &7
    }
}

impl Index<bool> for Two {
    type Output = u32;
    fn index(&self, _: bool) -> &u32 {
        &8
    }
}

struct Any;

trait Key {}

impl Key for u8 {}

impl<K: Key> Index<&K> for Any {
    type Output = u32;
    fn index(&self, _: &K) -> &u32 {
        &9
    }
}

fn keys(text: Text) {
    Two[&text.0];
    Two[&text];
    Any[&text.0];
    Any[&text];
}
