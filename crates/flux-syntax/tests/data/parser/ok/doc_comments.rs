//! Of the file.
#![allow(unused)]
//! After an inner attribute.

/// Of a struct.
#[derive(Clone)]
/// After an attribute.
pub struct S {
    /// Of a field.
    a: u8,
    //// Not a doc comment.
}

/** Of an enum. */
enum E {
    /// Of a variant.
    A,
    /*** Not a doc comment. */
    /**/
}

fn f(/** of a parameter */ a: u8) -> u8 {
    //! Of the function.
    /// Of a statement.
    let x = g(/** of an argument */ a, [/** of an element */ 1]);
    match x {
        //! Of the match.
        /// Of an arm.
        _ => {}
    }
    m! { /// Of anything.
    }
    /// Of the value.
    x
}
