//! Walking over text: characters from both ends, whitespace of every kind,
//! splitting, lines, searching and case conversion.
fn text_of(words: &[&str], separators: &[&str], count: usize, seed: &mut u64) -> String {
    let mut text = String::new();
    for _ in 0..count {
        *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        text += words[(*seed >> 33) as usize % words.len()];
        text += separators[(*seed >> 45) as usize % separators.len()];
    }
    text
}

fn main() {
    // Every character: its class, and alone and between others.
    let mut spaces = Vec::new();
    for c in '\0'..=char::MAX {
        let text = format!("a{c}b");
        let split: Vec<_> = text.split_whitespace().collect();
        assert_eq!(split.len(), if c.is_whitespace() { 2 } else { 1 }, "{c:?}");
        let around = format!("{c}x{c}");
        assert_eq!(around.trim_start().starts_with('x'), c.is_whitespace(), "{c:?}");
        assert_eq!(around.trim_end().ends_with('x'), c.is_whitespace() || c == 'x', "{c:?}");
        assert_eq!(around.trim().len() == 1, c.is_whitespace(), "{c:?}");
        if c.is_whitespace() {
            spaces.push(c);
        }
        let mut chars = text.chars();
        assert_eq!((chars.next(), chars.next_back(), chars.next(), chars.next()), (Some('a'), Some('b'), Some(c), None));
        let mut chars = text.chars();
        assert_eq!((chars.next_back(), chars.next_back(), chars.as_str()), (Some('b'), Some(c), "a"));
    }
    println!("{} {spaces:?}", spaces.len());

    let mut seed = 7;
    let words = ["", "a", "word", "\u{e9}t\u{e9}", "\u{65e5}\u{672c}\u{8a9e}", "\u{1f600}", "\u{85}x", "\u{a0}", "MiXeD", "\u{130}\u{3a3}", "0"];
    let separators = [" ", "  ", "\t", "\n", "\r\n", "\r", "\u{2003}", "\u{3000}", ",", ", ", "", "--", "\u{e9}"];
    for count in [0, 1, 2, 3, 5, 9, 17, 40, 200] {
        for _ in 0..20 {
            let text = text_of(&words, &separators, count, &mut seed);
            let chars: Vec<char> = text.chars().collect();
            assert_eq!(chars.iter().collect::<String>(), text);
            let mut back: Vec<char> = text.chars().rev().collect();
            back.reverse();
            assert_eq!(back, chars);
            assert_eq!(text.char_indices().map(|(i, c)| { assert!(text[i..].starts_with(c)); c }).count(), chars.len());
            assert_eq!(text.chars().count(), chars.len());
            assert_eq!(text.bytes().rev().map(u64::from).sum::<u64>(), text.as_bytes().iter().map(|&b| u64::from(b)).sum());
            // From both ends until they meet.
            let mut ends = text.chars();
            let mut met = 0;
            while ends.next().is_some() {
                met += 1;
                met += usize::from(ends.next_back().is_some());
            }
            assert_eq!(met, chars.len());

            // Whitespace, against a split by each character's class.
            let expected: Vec<&str> = text.split(char::is_whitespace).filter(|s| !s.is_empty()).collect();
            assert_eq!(text.split_whitespace().collect::<Vec<_>>(), expected);
            let mut reversed: Vec<_> = text.split_whitespace().rev().collect();
            reversed.reverse();
            assert_eq!(reversed, expected);
            let mut both = text.split_whitespace();
            let (first, last) = (both.next(), both.next_back());
            assert_eq!(first, expected.first().copied());
            assert_eq!(last, if expected.len() > 1 { expected.last().copied() } else { None });
            let ascii: Vec<&str> = text.split(|c: char| c.is_ascii_whitespace()).filter(|s| !s.is_empty()).collect();
            assert_eq!(text.split_ascii_whitespace().collect::<Vec<_>>(), ascii);
            assert_eq!(text.trim_start().trim_end(), text.trim());

            // Joined again, the parts are the text.
            assert_eq!(text.split(',').collect::<Vec<_>>().join(","), text);
            assert_eq!(text.split(", ").collect::<Vec<_>>().join(", "), text);
            assert_eq!(text.split('\u{e9}').collect::<Vec<_>>().join("\u{e9}"), text);
            assert_eq!(text.split_inclusive('\n').collect::<String>(), text);
            assert_eq!(text.splitn(3, ' ').collect::<Vec<_>>().join(" "), text);
            let mut parts: Vec<_> = text.rsplitn(3, ' ').collect();
            parts.reverse();
            assert_eq!(parts.join(" "), text);
            assert_eq!(text.split(['\n', ' ', ',']).count(), text.matches(['\n', ' ', ',']).count() + 1);
            assert_eq!(text.matches(',').count(), text.bytes().filter(|&b| b == b',').count());
            for (i, part) in text.match_indices("--").chain(text.match_indices('-')) {
                assert_eq!(&text[i..i + part.len()], part);
            }
            for c in [',', 'a', '\u{e9}', '\u{3000}', '\u{1f600}', 'z'] {
                let first = text.char_indices().find(|&(_, d)| d == c).map(|(i, _)| i);
                let last = text.char_indices().rev().find(|&(_, d)| d == c).map(|(i, _)| i);
                assert_eq!((text.find(c), text.rfind(c)), (first, last));
                assert_eq!((text.contains(c), text.split_once(c).is_some()), (first.is_some(), first.is_some()));
            }
            let lines: Vec<&str> = text.lines().collect();
            let mut expected: Vec<&str> = text.split('\n').collect();
            if expected.last() == Some(&"") {
                expected.pop();
            }
            let ends = expected.len();
            for (i, line) in expected.iter_mut().enumerate() {
                if i + 1 < ends || text.ends_with('\n') {
                    *line = line.strip_suffix('\r').unwrap_or(line);
                }
            }
            assert_eq!(lines, expected);

            let (lower, upper) = (text.to_lowercase(), text.to_uppercase());
            let ascii: String = text.chars().map(|c| c.to_ascii_uppercase()).collect();
            assert_eq!(text.to_ascii_uppercase(), ascii);
            assert_eq!(upper, text.chars().flat_map(char::to_uppercase).collect::<String>());
            let hash = |s: &str| s.bytes().fold(5381u64, |h, b| h.wrapping_mul(33) ^ u64::from(b));
            println!("{count} {:x} {:x} {:x} {}", hash(&text), hash(&lower), hash(&upper), lines.len());
        }
    }
    // ASCII runs of each length before a character that is not.
    for len in 0..70 {
        for tail in ["", "\u{130}", "\u{3a3}", "\u{df}", "Z"] {
            let text: String = (0..len).map(|i| (b'A' + i % 58) as char).collect::<String>() + tail;
            println!("{} {}", text.to_lowercase(), text.to_uppercase());
        }
    }
    for text in ["a\r", "\r\n", "\n", "\r", "a\n\nb", "a\r\r\nb\n", "\n\r", "x"] {
        println!("{:?}", text.lines().collect::<Vec<_>>());
    }
    println!("{:?} {:?}", "".split(',').collect::<Vec<_>>(), ",".split(',').collect::<Vec<_>>());
    println!("{:?} {:?}", "".split_whitespace().next(), "abc".split("").collect::<Vec<_>>());
}
