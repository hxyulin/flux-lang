#[derive(Debug)]
struct Message<'a>(&'a str);

impl PartialEq<str> for Message<'_> {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

fn main() {
    let message = Message("matched");
    let text = String::from("matched");
    assert_eq!(message, *text.as_str());
    assert_ne!(message, *"other", "different text");
    let left: &[u32] = &[2, 3, 5];
    let right: &[u32] = &[2, 3, 5];
    assert_eq!(*left, *right, "same slice");

    #[cfg(panic = "unwind")]
    {
        std::panic::set_hook(Box::new(|info| {
            println!("{}", info.payload_as_str().unwrap());
        }));
        let other: &[u32] = &[2, 3, 7];
        let result = std::panic::catch_unwind(|| assert_eq!(*left, *other, "different slice"));
        assert!(result.is_err());
    }

    println!("{}", text.len());
}
