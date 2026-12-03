use std::rc::Rc;
use std::sync::Arc;

fn update(callback: impl FnOnce()) {
    callback();
}

fn rc_count(count: &mut usize) {
    let borrowed = Rc::new(&*count);
    let before = **borrowed;
    update(|| *count += 1);
    assert_eq!(*count, before + 1);
}

fn arc_count(count: &mut usize) {
    let borrowed = Arc::new(&*count);
    let before = **borrowed;
    update(|| *count += 1);
    assert_eq!(*count, before + 1);
}

fn main() {
    let mut count = 40;
    rc_count(&mut count);
    arc_count(&mut count);
    println!("{count}");
}
