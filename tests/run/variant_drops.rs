// Drops of enums whose variant a test before them has decided, and of those
// whose variant changes after the test.
use std::cell::{Cell, RefCell};

struct Noisy(&'static str);

impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

enum Value {
    Nothing,
    Number(i32),
    Text(Noisy),
    Pair(Noisy, Noisy),
    Nested(Option<Noisy>, u8),
}

#[inline(never)]
fn peek(at: &mut usize) -> Result<Option<u8>, Noisy> {
    let bytes = b" \n\tx";
    if *at == 9 {
        return Err(Noisy("error"));
    }
    Ok(bytes.get(*at).copied())
}

fn spaces(at: &mut usize) -> Result<Option<u8>, Noisy> {
    loop {
        match peek(at)? {
            Some(b' ' | b'\n' | b'\t') => *at += 1,
            other => return Ok(other),
        }
    }
}

#[inline(never)]
fn value(kind: u8) -> Value {
    match kind {
        0 => Value::Nothing,
        1 => Value::Number(7),
        2 => Value::Text(Noisy("text")),
        3 => Value::Pair(Noisy("left"), Noisy("right")),
        4 => Value::Nested(Some(Noisy("nested")), 1),
        _ => Value::Nested(None, 2),
    }
}

fn arms(kind: u8) -> i32 {
    let v = value(kind);
    let result = match v {
        Value::Nothing => 0,
        Value::Number(n) if n > 100 => 1,
        Value::Number(_) => 2,
        Value::Text(ref t) => t.0.len() as i32,
        Value::Pair(_, ref right) => right.0.len() as i32,
        Value::Nested(Some(_), _) => 5,
        Value::Nested(None, n) => n as i32,
    };
    println!("arm {result}");
    result
}

fn partly_moved(kind: u8) {
    let v = value(kind);
    match v {
        Value::Pair(left, _) => println!("took {}", left.0),
        Value::Text(t) => println!("took {}", t.0),
        Value::Nothing | Value::Number(_) => println!("nothing to take"),
        Value::Nested(..) => println!("left nested"),
    }
    println!("end of partly_moved");
}

fn reassigned(kind: u8) {
    let mut v = value(kind);
    if let Value::Nothing | Value::Number(_) = v {
        v = Value::Text(Noisy("reassigned"));
    }
    println!("after reassigning");
    if matches!(v, Value::Text(_)) {
        println!("text now");
    }
}

fn borrowed() {
    let mut v = value(0);
    if let Value::Nothing = v {
        let slot = &mut v;
        *slot = Value::Text(Noisy("through a borrow"));
    }
    println!("after borrowing");
}

fn replaced() {
    let mut v = Some(Noisy("first"));
    for round in 0..3 {
        match v {
            Some(ref old) => println!("{round}: {}", old.0),
            None => println!("{round}: none"),
        }
        let old = std::mem::replace(&mut v, if round == 0 { None } else { Some(Noisy("later")) });
        println!("replaced {}", old.is_some());
    }
}

fn raw() {
    let mut v: Option<Noisy> = None;
    let slot = &raw mut v;
    if v.is_none() {
        // SAFETY: `slot` points to `v`, which nothing borrows.
        unsafe { *slot = Some(Noisy("through a raw pointer")) };
    }
    match v {
        None => println!("none"),
        Some(_) => println!("some"),
    }
}

fn cells() {
    let cell = Cell::new(None);
    if cell.take().is_none() {
        cell.set(Some(Noisy("in a cell")));
    }
    let ref_cell = RefCell::new(None);
    if ref_cell.borrow().is_none() {
        *ref_cell.borrow_mut() = Some(Noisy("in a RefCell"));
    }
    let inner = ref_cell.into_inner();
    println!("inner {}", inner.is_some());
}

fn flags(kind: u8, take: bool) {
    let v = value(kind);
    let number = matches!(v, Value::Nothing | Value::Number(_));
    if take && !number {
        consume(v);
    }
    println!("number {number}");
}

#[inline(never)]
fn consume(v: Value) {
    if let Value::Text(t) = &v {
        println!("consume {}", t.0);
    }
}

fn toggles() {
    let mut v: Result<Noisy, i32> = Err(0);
    for i in 0..5 {
        v = match v {
            Err(n) if n < 2 => Err(n + 1),
            Err(_) => Ok(Noisy("made")),
            Ok(noisy) => {
                println!("have {}", noisy.0);
                Err(i)
            }
        };
    }
    println!("toggled {}", v.is_ok());
}

fn tuples(kind: u8) {
    let pair = (value(kind), Some(Noisy("second")));
    match (&pair.0, &pair.1) {
        (Value::Nothing, Some(_)) => println!("nothing and some"),
        _ => println!("other"),
    }
    let (first, second) = pair;
    match second {
        None => {}
        Some(noisy) => println!("moved {}", noisy.0),
    }
    println!("first {}", matches!(first, Value::Nothing));
}

fn early(kind: u8) -> Option<i32> {
    let v = value(kind);
    let Value::Number(n) = v else {
        println!("not a number");
        return None;
    };
    Some(n)
}

fn main() {
    let mut at = 0;
    println!("{:?} at {at}", spaces(&mut at).map_err(|e| e.0));
    at = 9;
    println!("{:?}", spaces(&mut at).map_err(|e| e.0));
    for kind in 0..6 {
        println!("kind {kind}");
        arms(kind);
        partly_moved(kind);
        reassigned(kind);
        flags(kind, false);
        flags(kind, true);
        tuples(kind);
        println!("{:?}", early(kind));
    }
    borrowed();
    replaced();
    raw();
    cells();
    toggles();
}
