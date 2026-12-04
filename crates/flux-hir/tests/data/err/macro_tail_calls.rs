macro_rules! statements { () => { let x = 1; x } }
macro_rules! empty { () => {} }
macro_rules! two { () => { one(); one() } }
fn one() {}

fn tail_statements() -> i32 { statements!() }
fn tail_empty() { empty!() }
fn tail_two() { two![] }
fn braced() -> i32 { empty! {} two! {} statements! {} }
