#[derive(Debug)]
struct First(u32);
#[derive(Debug)]
struct Other;
impl std::fmt::Display for First {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "first {}", self.0)
    }
}
impl std::fmt::Display for Other {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("other")
    }
}
impl std::error::Error for First {}
impl std::error::Error for Other {}

#[derive(Debug)]
struct Wrapped(First);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "wrapped {}", self.0)
    }
}

impl std::error::Error for Wrapped {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

fn print_source(error: impl std::error::Error) {
    println!(
        "{}",
        error.source().unwrap().downcast_ref::<First>().unwrap()
    );
}

fn main() {
    let mut x = First(7);
    let e: &mut (dyn std::error::Error + 'static) = &mut x;
    assert!(e.is::<First>());
    assert!(!e.is::<Other>());
    assert!(e.downcast_ref::<Other>().is_none());
    e.downcast_mut::<First>().unwrap().0 = 9;
    println!("{}", e.downcast_ref::<First>().unwrap());
    print_source(&Wrapped(First(12)));

    use std::io::{Error, ErrorKind};
    let error = Error::new(ErrorKind::InvalidData, First(25));
    let error = error.downcast::<Other>().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    println!("{}", error.downcast::<First>().unwrap());
    let error = Error::from_raw_os_error(2);
    assert_eq!(error.downcast::<First>().unwrap_err().raw_os_error(), Some(2));

    use core::cell::{BorrowError, BorrowMutError, RefCell};
    let cell = RefCell::new(1);
    let guard = cell.borrow_mut();
    let borrow_error = Error::other(cell.try_borrow().unwrap_err());
    let borrow_mut_error = Error::other(cell.try_borrow_mut().unwrap_err());
    drop(guard);
    assert!(borrow_error.downcast::<BorrowError>().is_ok());
    assert!(borrow_mut_error.downcast::<BorrowMutError>().is_ok());
}
