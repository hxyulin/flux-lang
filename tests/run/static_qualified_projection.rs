use std::marker::PhantomData;

trait FromTemplate {
    type Template;
}

struct Keyboard<T: Clone + 'static>(PhantomData<fn() -> T>);
struct KeyboardTemplate<T: Clone + 'static>(PhantomData<fn() -> T>);

impl<T: Clone + 'static> FromTemplate for Keyboard<T> {
    type Template = KeyboardTemplate<T>;
}

impl<T: Clone + 'static> KeyboardTemplate<T> {
    const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T: Clone + 'static> Keyboard<T> {
    const TEMPLATE: <Self as FromTemplate>::Template =
        <Keyboard<T> as FromTemplate>::Template::new();
}

struct InitTemplate<T>(PhantomData<T>);

impl<T> Default for InitTemplate<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

trait Scene: 'static {
    fn name(&self) -> &'static str;
}

impl<T: Clone + 'static> Scene for InitTemplate<KeyboardTemplate<T>> {
    fn name(&self) -> &'static str {
        "keyboard"
    }
}

trait SceneComponent {
    fn scene() -> impl Scene;
}

impl<T: Clone + 'static> SceneComponent for Keyboard<T> {
    fn scene() -> impl Scene {
        <InitTemplate<<Keyboard<T> as FromTemplate>::Template> as Default>::default()
    }
}

fn main() {
    let _ = Keyboard::<String>::TEMPLATE;
    println!("{}", Keyboard::<String>::scene().name());
}
