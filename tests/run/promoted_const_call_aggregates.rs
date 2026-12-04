//! Borrowed struct literals and array repeats live forever when they store
//! named constants, even ones whose initializers call functions.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Scalar,
    Vector(u8),
}

struct Form {
    shape: Shape,
    params: &'static [Shape],
    returns: &'static [Shape],
}

const fn lanes(width: u32) -> (u8, u8) {
    match width {
        128 => (16, 1),
        256 => (32, 2),
        _ => unreachable!(),
    }
}

const GLOBAL: Shape = Shape::Vector(lanes(256).1);

fn repeated() -> &'static [Shape] {
    const V: Shape = Shape::Vector(lanes(128).0);
    &[V; 3]
}

fn form(id: u8) -> Option<&'static Form> {
    Some(match id {
        0 => {
            const V: Shape = Shape::Vector(lanes(256).0);
            &Form {
                shape: V,
                params: &[V; 2],
                returns: &[GLOBAL],
            }
        }
        1 => {
            const SIGNATURE: (&[Shape], &[Shape]) = (&[GLOBAL, Shape::Scalar], &[]);
            &Form {
                shape: GLOBAL,
                params: SIGNATURE.0,
                returns: SIGNATURE.1,
            }
        }
        _ => return None,
    })
}

fn generic<T>(_: T) -> &'static Form {
    &Form {
        shape: GLOBAL,
        params: &[GLOBAL; 1],
        returns: &[],
    }
}

fn main() {
    println!("{:?}", repeated());
    for id in 0..3 {
        match form(id) {
            Some(form) => println!("{:?} {:?} {:?}", form.shape, form.params, form.returns),
            None => println!("none"),
        }
    }
    println!("{:?} {:?}", generic(1u8).params, generic("x").returns.len());
}
