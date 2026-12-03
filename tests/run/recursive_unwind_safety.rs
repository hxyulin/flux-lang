use std::panic::UnwindSafe;

struct Node {
    next: *mut Node,
}

struct Token<'a>(&'a u32);

fn with_token<F: for<'a> FnOnce(Token<'a>) -> u32 + UnwindSafe>(callback: F) -> u32 {
    let value = 42;
    callback(Token(&value))
}

fn call(pointer: *mut Node, callback: for<'a> fn(Token<'a>, *mut Node) -> u32) -> u32 {
    with_token(|token| callback(token, pointer))
}

fn read_if_present(token: Token<'_>, node: *mut Node) -> u32 {
    if node.is_null() { 0 } else { *token.0 }
}

fn main() {
    let mut node = Node {
        next: core::ptr::null_mut(),
    };
    println!("{}", call(&mut node, read_if_present));
    assert!(node.next.is_null());
}
