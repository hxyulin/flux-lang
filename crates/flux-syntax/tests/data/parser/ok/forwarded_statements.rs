macro_rules! statements {
    ({ $($statement:stmt)* }) => {{
        $($statement)*
        42
    }};
}

fn main() {
    let mut value = 0;
    statements!({ value += 3; value += 4 });
}
