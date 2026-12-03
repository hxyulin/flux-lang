fn main() {
    #[cfg(panic = "unwind")]
    {
        std::panic::set_hook(Box::new(|info| println!("{:?}", info.payload_as_str())));
        assert!(std::panic::catch_unwind(|| panic!("literal")).is_err());
        assert!(std::panic::catch_unwind(|| std::panic::panic_any(String::from("owned"))).is_err());
        assert!(std::panic::catch_unwind(|| std::panic::panic_any(17u32)).is_err());
    }
}
