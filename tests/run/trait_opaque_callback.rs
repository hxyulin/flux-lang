struct World(u32);
type ParseResult<T = (), E = Box<dyn std::error::Error + Send + Sync>> = Result<T, E>;

trait Spawn {
    fn spawn(self) -> impl FnMut(&mut World) -> ParseResult;
}

impl<F: FnMut() -> u32 + Send + Sync + 'static> Spawn for F {
    fn spawn(mut self) -> impl FnMut(&mut World) -> ParseResult {
        move |world: &mut World| -> ParseResult {
            world.0 = self();
            Ok(())
        }
    }
}

trait Choose {
    fn choose(self) -> impl FnMut(&u32) -> &u32;
}

struct Picker;

impl Choose for Picker {
    fn choose(self) -> impl FnMut(&u32) -> &u32 {
        fn retain(value: &u32) -> &u32 {
            value
        }
        retain
    }
}

fn main() {
    let mut world = World(0);
    (|| 42).spawn()(&mut world).unwrap();
    println!("{}", world.0);
    println!("{}", Picker.choose()(&world.0));
}
