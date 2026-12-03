struct Environment<'env>(&'env u32);

trait Reference {
    type Kind<'env>: 'env;
}

struct Borrowed;

impl Reference for Borrowed {
    type Kind<'env> = &'env u32;
}

fn within<'outer, Callback, T, E>(
    mut environment: Environment<'outer>,
    callback: Callback,
) -> Result<T::Kind<'outer>, E>
where
    Callback: for<'inner> FnOnce(&mut Environment<'inner>) -> Result<T::Kind<'inner>, E>,
    T: Reference,
{
    callback(&mut environment)
}

fn read<'env>(environment: &mut Environment<'env>) -> Result<&'env u32, ()> {
    Ok(environment.0)
}

fn main() {
    let value = 42;
    let borrowed = within::<_, Borrowed, ()>(Environment(&value), read).unwrap();
    println!("{borrowed}");
}
