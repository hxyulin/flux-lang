struct View<'a> {
    value: Option<&'a u32>,
    id: u32,
}

trait Reference {
    type Kind<'a>;

    fn wrap<'a>(id: u32) -> Self::Kind<'a>;
}

struct Local;

impl Reference for Local {
    type Kind<'a> = View<'a>;

    fn wrap<'a>(id: u32) -> Self::Kind<'a> {
        View { value: None, id }
    }
}

fn wrap<'out, T: Reference>(id: u32) -> T::Kind<'out> {
    T::wrap::<'out>(id)
}

struct Registry<'persistent>(&'persistent u32);

impl Registry<'_> {
    fn new_view<'selected>(self, id: u32) -> View<'selected> {
        View {
            value: None,
            id: id + *self.0,
        }
    }
}

fn checked<'a>(seed: &u32, value: &'a u32) -> View<'a> {
    let registry = Registry(seed);
    let mut view = registry.new_view::<'a>(wrap::<'a, Local>(24).id);
    view.value = Some(value);
    view
}

fn main() {
    let origin = 5;
    let view = checked(&18, &origin);
    assert_eq!(view.value, Some(&5));
    println!("{}", view.id);
}
