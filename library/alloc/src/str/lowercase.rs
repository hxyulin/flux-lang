//! Unicode default lowercase, including the language-independent Final_Sigma rule.
//! Mapping/property facts derive from Rust's Unicode 18.0.0 tables; the sigma
//! context follows Unicode's default casing algorithm, as Rust alloc/str.rs does.
use crate::string::String;

#[path = "lowercase_data.rs"]
mod data;

fn in_ranges(point: u32, ranges: &[(u32, u32)]) -> bool {
    let mut low = 0;
    let mut high = ranges.len();
    while low < high {
        let mid = low + (high - low) / 2;
        if ranges[mid].1 < point {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low < ranges.len() && ranges[low].0 <= point
}
pub(super) fn is_cased(value: char) -> bool {
    in_ranges(value as u32, &data::CASED)
}
pub(super) fn is_case_ignorable(value: char) -> bool {
    in_ranges(value as u32, &data::CASE_IGNORABLE)
}

fn final_sigma(input: &str, index: usize) -> bool {
    let mut before = input[..index].chars();
    let mut preceded = false;
    while let Some(value) = before.next_back() {
        if !is_case_ignorable(value) {
            preceded = is_cased(value);
            break;
        }
    }
    if !preceded {
        return false;
    }
    let after = input[index + 'Σ'.len_utf8()..].chars();
    for value in after {
        if !is_case_ignorable(value) {
            return !is_cased(value);
        }
    }
    true
}

fn push_mapping(output: &mut String, value: char) {
    if value.is_ascii() {
        output.push(value.to_ascii_lowercase());
        return;
    }
    for &(from, to) in data::MULTI.iter() {
        if from == value {
            output.push_str(to);
            return;
        }
    }
    let point = value as u32;
    let mut low = 0;
    let mut high = data::SIMPLE.len();
    while low < high {
        let mid = low + (high - low) / 2;
        if data::SIMPLE[mid].1 < point {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low < data::SIMPLE.len() {
        let (first, _, stride, mapped) = data::SIMPLE[low];
        if point >= first && (point - first).is_multiple_of(stride) {
            // The generator checks every scalar, including stride parity holes.
            output.push(char::from_u32(mapped + point - first).unwrap());
            return;
        }
    }
    output.push(value);
}

/// Changes the case of the string's leading ASCII, eight bytes at a time, as
/// rustc does. Returns the converted prefix and where the rest starts, which is
/// a character boundary.
pub(super) fn convert_while_ascii(input: &str, lower: bool) -> (String, usize) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    // Adding `0x80 - first` sets a byte's high bit once it reaches `first`.
    let (first, after) = if lower {
        (b'A', b'Z' + 1)
    } else {
        (b'a', b'z' + 1)
    };
    let bytes = input.as_bytes();
    let mut output = crate::vec::Vec::<u8>::with_capacity(bytes.len());
    let target = output.as_mut_ptr();
    let mut start = 0;
    while start + 8 <= bytes.len() {
        // SAFETY: the loop condition keeps all eight bytes inside `bytes`.
        let word = unsafe { bytes.as_ptr().add(start).cast::<u64>().read_unaligned() };
        if word & HIGH != 0 {
            break;
        }
        // Each byte is below 0x80, so neither sum carries into the next byte.
        let letters = word.wrapping_add(ONES * u64::from(0x80 - first))
            & !word.wrapping_add(ONES * u64::from(0x80 - after))
            & HIGH;
        // The high bit shifted down two places is 0x20, the case bit.
        let changed = if lower {
            word + (letters >> 2)
        } else {
            word - (letters >> 2)
        };
        // SAFETY: the capacity is `bytes.len()`, which is past these bytes.
        unsafe { target.add(start).cast::<u64>().write_unaligned(changed) };
        start += 8;
    }
    // SAFETY: the loop wrote the first `start` bytes.
    unsafe { output.set_len(start) };
    // SAFETY: every converted byte is ASCII, so the prefix is UTF-8.
    (unsafe { String::from_utf8_unchecked(output) }, start)
}

pub(super) fn convert(input: &str) -> String {
    let (mut output, start) = convert_while_ascii(input, true);
    for (index, value) in input[start..].char_indices() {
        let index = start + index;
        if value == 'Σ' {
            output.push(if final_sigma(input, index) {
                'ς'
            } else {
                'σ'
            });
        } else {
            push_mapping(&mut output, value);
        }
    }
    output
}
