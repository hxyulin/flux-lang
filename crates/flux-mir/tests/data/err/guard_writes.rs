// Guards may not change what their match tests or binds.
struct S {
    a: Option<String>,
    b: u32,
}

fn assign(mut x: Option<String>) {
    match x {
        Some(_) if { x = None; true } => {}
        _ => {}
    }
}

fn take(mut x: Option<String>) {
    match x {
        Some(_) if { x.take(); true } => {}
        _ => {}
    }
}

fn later_arm(mut x: Option<String>) {
    match x {
        _ if { x = None; false } => {}
        Some(_) => {}
        None => {}
    }
}

fn through_reference(r: &mut Option<String>) {
    match *r {
        Some(_) if { *r = None; true } => {}
        _ => {}
    }
}

fn boxed(mut b: Box<Option<String>>) {
    match *b {
        Some(_) if { b = Box::new(None); true } => {}
        _ => {}
    }
}

fn field(mut s: S) {
    match s {
        S { b: 3, .. } if { s.b = 4; true } => {}
        S { a: Some(ref q), .. } if { s.a = None; true } => {}
        _ => {}
    }
}

fn binding(mut x: Option<String>) {
    match x {
        Some(mut s) if { s.push('a'); true } => {}
        Some(ref mut s) if { *s = String::new(); true } => {}
        _ => {}
    }
}

fn let_guard(mut x: Option<String>) {
    match x {
        Some(_) if let Some(_) = { x = None; Some(1) } => {}
        _ => {}
    }
}

fn allowed(mut s: S, mut other: u32) {
    match s {
        S { a: Some(_), .. } if { other += 1; other > 1 } => s.b = 1,
        S { b: 3, .. } if { s.b == 3 } => s = S { a: None, b: 1 },
        _ => s.a = None,
    }
}

fn main() {}
