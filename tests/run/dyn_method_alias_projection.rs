trait Input {
    type Inner<'a>;
}

struct RefInput;

impl Input for RefInput {
    type Inner<'a> = &'a u32;
}

trait Run {
    type In: Input;

    fn run(&mut self, input: InputFor<'_, Self>) -> u32;
}

type InputFor<'a, S> = InnerInput<'a, S>;
type InnerInput<'a, S> = <<S as Run>::In as Input>::Inner<'a>;

struct Add(u32);

impl Run for Add {
    type In = RefInput;

    fn run(&mut self, input: &u32) -> u32 {
        self.0 + *input
    }
}

fn invoke(run: &mut dyn Run<In = RefInput>, value: &u32) -> u32 {
    run.run(value)
}

fn main() {
    println!("{}", invoke(&mut Add(15), &27));
}
