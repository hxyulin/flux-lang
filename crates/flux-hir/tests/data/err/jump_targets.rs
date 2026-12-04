const CONST: i32 = { return 5; };
static STATIC: i32 = { return 5 };
enum E { A = { return 3 }, B }

fn const_blocks() {
    let _: i32 = const { return 5 };
    'a: loop {
        const { break };
        const { break 'a };
        const { continue };
        const { loop { break } };
    }
}

fn while_conditions(mut n: i32) {
    loop {
        while { if n > 3 { break } true } { n += 1; }
        while { if n > 3 { continue } true } { n += 1; }
        'a: while { if n > 3 { break 'a } true } { break }
        while { loop { break } true } { continue }
    }
}

const CLOSURE: fn() -> i32 = || return 3;
