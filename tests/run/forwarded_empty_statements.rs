macro_rules! apply {
    ({ $($statement:stmt)* }) => {{
        $($statement)*
        42
    }};
}

macro_rules! forward {
    ($statement:stmt) => {
        apply!({ $statement })
    };
}

macro_rules! tail {
    ($statement:stmt) => {{ $statement }};
}

fn main() {
    let mut total = 0;
    #[allow(redundant_semicolons)]
    let value = apply!({ total += 2; total += 3 });
    let forwarded = forward!(total += 4);
    let tail = tail!(total + 1);
    println!("{total} {value} {forwarded} {tail}");
}
