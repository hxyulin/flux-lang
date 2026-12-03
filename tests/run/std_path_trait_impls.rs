use std::borrow::Cow;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let path = Path::new("a//./b");
    let mut owned = PathBuf::from("a/b");
    let raw = OsStr::new("a//b");
    let cow_path: Cow<'_, Path> = Cow::Borrowed(path);
    let cow_os: Cow<'_, OsStr> = Cow::Owned(OsString::from("a/c"));
    println!(
        "{} {} {} {} {}",
        owned == raw,
        cow_path == owned,
        path == "a/b",
        raw < cow_os,
        &*owned < cow_os
    );
    println!(
        "{:?} {:?}",
        cow_path.partial_cmp(&raw),
        cow_os.partial_cmp(&owned)
    );
    let shared: Arc<Path> = Arc::from(&mut *owned);
    owned.push("c");
    println!("{:?} {:?}", &*shared, owned);

    let mut source = String::from("world");
    let view = AsMut::<str>::as_mut(&mut source);
    view.make_ascii_uppercase();
    let boxed: Box<str> = Box::from(view);
    let collected: Box<str> = ["hello ", &*boxed].into_iter().collect();
    println!(
        "{} {} {}",
        collected,
        String::try_from(vec![b'x']).unwrap(),
        String::try_from(CString::from(c"y")).unwrap()
    );

    let shared: Arc<CStr> = Arc::from(c"arc");
    let counted: Rc<CStr> = Rc::from(CString::from(c"rc"));
    let empty = Box::<CStr>::default();
    println!("{:?} {:?} {:?}", &*shared, &*counted, &*empty);

    let box_pin: Pin<Box<[u8]>> = Pin::default();
    let rc_pin: Pin<Rc<i32>> = Pin::default();
    let arc_pin: Pin<Arc<i32>> = Pin::default();
    println!("{} {} {}", box_pin.is_empty(), *rc_pin, *arc_pin);

    let mut instant = std::time::Instant::now();
    let before = instant;
    let step = std::time::Duration::from_millis(1);
    instant += step;
    println!("{}", instant.duration_since(before).as_millis());
    instant -= step;
    println!("{}", instant == before);
}
