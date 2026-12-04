fn alternatives(v: (i32, i32)) {
    match v { (mut x, 1) | (mut x, mut x) => {} }
    match (1, v) { (x, (x, 1) | (x, _)) => {} }
    match v { (x, _) | (_, x) => {} }
}

fn parameters(x: i32, (Ok(y) | Err(y)): Result<i32, i32>, (x, y): (i32, i32)) {}

fn closures() {
    let _ = |x: i32, (x, _): (i32, i32)| {};
}

fn modes(v: (i32, i32)) {
    match v { (x, 1) | (ref x, _) => {} }
    match v { (ref mut x, 1) | (x, _) => {} }
}
