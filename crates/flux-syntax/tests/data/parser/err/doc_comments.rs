struct Field {
    a: u8, /// after the last field
}

struct Inner {
    //! in a list of fields
    a: u8,
}

enum Variant {
    A /// before the comma
    ,
}

fn statement() {
    let x = 1; /// after the last statement
}

fn expression() /** before a body */ {
    f(1, /// after the last argument
    );
}

mod module {
    fn f() {}
    //! after an item
    /// after the last item
}

//! after an item
fn f() {}

/// at the end
