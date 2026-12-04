// Substring search against a search at every offset, over small alphabets
// where needles repeat themselves, and `find` on single bytes and characters.
fn naive(haystack: &str, needle: &str) -> Vec<usize> {
    (0..=haystack.len()).filter(|&i| haystack.as_bytes()[i..].starts_with(needle.as_bytes())).collect()
}

fn check(haystack: &str, needle: &str) -> usize {
    let all = naive(haystack, needle);
    assert_eq!(haystack.find(needle), all.first().copied(), "{haystack} {needle}");
    assert_eq!(haystack.rfind(needle), all.last().copied(), "{haystack} {needle}");
    if needle.is_empty() {
        return 0;
    }
    let mut next = 0;
    let mut forward = Vec::new();
    for &at in &all {
        if at >= next {
            forward.push(at);
            next = at + needle.len();
        }
    }
    let mut end = usize::MAX;
    let mut backward = Vec::new();
    for &at in all.iter().rev() {
        if at + needle.len() <= end {
            backward.push(at);
            end = at;
        }
    }
    assert!(haystack.match_indices(needle).map(|m| m.0).eq(forward.iter().copied()), "{haystack} {needle}");
    assert!(haystack.rmatch_indices(needle).map(|m| m.0).eq(backward), "{haystack} {needle}");
    assert_eq!(haystack.split(needle).count(), forward.len() + 1);
    forward.len()
}

fn main() {
    let mut seed = 12345u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut found = 0;
    for round in 0..4000 {
        let letters = [&["a", "b"][..], &["a", "b", "c"], &["é", "è", "a"]][round % 3];
        let period: String = (0..1 + random(9)).map(|_| letters[random(letters.len())]).collect();
        let length = random(50);
        let mut needle: String = period.repeat(1 + length / period.len());
        if random(2) == 0 {
            needle.push_str(letters[random(letters.len())]);
        }
        let mut haystack = String::new();
        while haystack.len() < 200 {
            match random(4) {
                0 => haystack.push_str(&needle),
                1 => haystack.push_str(letters[random(letters.len())]),
                _ => haystack.push_str(&period),
            }
        }
        found += check(&haystack, &needle);
    }
    println!("{found}");

    let text = "a\u{80}\u{101}ꁁ\u{7f}\0x".repeat(3);
    for c in ['a', '\u{80}', '\u{101}', '\u{1}', 'ꁁ', '\u{7f}', '\0', 'x', 'y'] {
        println!("{:?} {:?} {}", text.find(c), text.rfind(c), text.matches(c).count());
    }
    for start in 0..20 {
        let line = format!("{}\n{}", "-".repeat(start), "=".repeat(20 - start));
        println!("{:?} {:?}", line.lines().map(str::len).collect::<Vec<_>>(), line.rfind('-'));
    }
    let long = "a".repeat(200_000);
    println!("{:?} {:?}", long.find(&("a".repeat(20_000) + "b")), long.rfind(&("b".to_string() + &long[..20_000])));
}
