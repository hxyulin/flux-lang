// What must be known about a type where it is used.

fn negation() {
    let neg = |a| -a;
    neg(2.5);
}

fn not() {
    let not = |b| !b;
    not(true);
}

fn let_slice() {
    let [a, b] = Default::default();
    let x: u8 = a;
    let y: u8 = b;
}

fn let_else_slice() {
    let [a] = Default::default() else { return };
    let x: u8 = a;
}

fn match_slice() -> u8 {
    match Default::default() {
        [a, b] => a,
    }
}
