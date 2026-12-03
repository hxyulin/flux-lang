use std::any::{Any, TypeId};

trait Family {
    type Output<'a>;
}

struct Owned;

impl Family for Owned {
    type Output<'a> = Option<&'a u8>;
}

fn id<T: Family>() -> TypeId
where
    T::Output<'static>: 'static,
{
    let direct = TypeId::of::<T::Output<'static>>();
    let inside_closure = || TypeId::of::<T::Output<'static>>();
    assert_eq!(direct, inside_closure());
    direct
}

fn is_family_value<T: Family>(value: &dyn Any) -> bool
where
    T::Output<'static>: 'static,
{
    value.is::<Option<T::Output<'static>>>()
}

fn main() {
    assert_eq!(id::<Owned>(), TypeId::of::<Option<&'static u8>>());
    let value = Some(Some(&3_u8));
    assert!(is_family_value::<Owned>(&value));
    println!("static associated output");
}
