const FLOOR: usize = "Aé🌙Z".floor_char_boundary(5);
const CEIL: usize = "Aé🌙Z".ceil_char_boundary(5);

#[allow(deprecated)]
fn main() {
    assert_eq!((FLOOR, CEIL), (3, 7));
    assert_eq!("é".floor_char_boundary(usize::MAX), 2);
    assert_eq!("é".ceil_char_boundary(usize::MAX), 2);

    let mut bytes = *b"a\xc3\xa9z";
    let text = str::from_utf8_mut(&mut bytes).unwrap();
    assert!(text.split_at_mut_checked(2).is_none());
    let (left, right) = text.split_at_mut(3);
    left.make_ascii_uppercase();
    right.make_ascii_uppercase();
    assert_eq!(text, "AéZ");
    unsafe { text.slice_mut_unchecked(3, 4).make_ascii_lowercase() };
    let text = unsafe { str::from_utf8_unchecked_mut(&mut bytes) };
    let middle = unsafe { text.slice_unchecked(1, 3) };
    let range = text.substr_range(middle).unwrap();
    assert_eq!((range.start, range.end), (1, 3));
    assert_eq!(text, "Aéz");

    assert_eq!("[x]".strip_circumfix('[', ']'), Some("x"));
    assert_eq!("[x]".trim_prefix('['), "x]");
    assert_eq!("[x]".trim_suffix(']'), "[x");
    assert_eq!("\"".strip_circumfix('"', '"'), None);
    let split: Vec<_> = "alpha::beta::".rsplit_terminator("::").collect();
    assert_eq!(split, ["beta", "alpha"]);
    let lines: Vec<_> = "a\r\n\r\nb\r".lines_any().rev().collect();
    assert_eq!(lines, ["b\r", "", "a"]);
    assert_eq!('z'.escape_unicode().len(), 6);
    assert_eq!(
        "Aé🌙".escape_unicode().to_string(),
        "\\u{41}\\u{e9}\\u{1f319}"
    );

    let boxed = "boxed".to_owned().into_boxed_str();
    let pointer = boxed.as_ptr();
    let bytes = boxed.into_boxed_bytes();
    assert_eq!(bytes.as_ptr(), pointer);
    let boxed = unsafe { std::str::from_boxed_utf8_unchecked(bytes) };
    let text = boxed.into_string();
    assert_eq!(text.as_ptr(), pointer);
    println!("{text} {}", "Aé🌙".escape_unicode());
}
