macro_rules! suffix {
    () => {
        "named"
    };
}

#[unsafe(export_name = concat!("flux_test_", suffix!()))]
extern "C" fn provide(input: u32) -> u32 {
    input + 5
}

struct Provider;

impl Provider {
    #[unsafe(export_name = "flux_test_associated")]
    extern "C" fn provide(input: u32) -> u32 {
        input + 9
    }
}

unsafe extern "C" {
    #[link_name = "flux_test_named"]
    safe fn named(input: u32) -> u32;
    #[link_name = "flux_test_associated"]
    safe fn associated(input: u32) -> u32;
}

fn main() {
    println!("{} {}", named(10), associated(20));
}
