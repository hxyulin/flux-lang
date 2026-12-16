//! Byte strings in JSON records.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// Bytes that a record stores as hexadecimal text. An array of numbers takes
/// almost twice the space and several times as long to parse.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HexBytes(pub(crate) Vec<u8>);

impl Serialize for HexBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let text: String = (self.0.iter())
            .flat_map(|byte| [byte >> 4, byte & 15])
            .map(|digit| char::from(DIGITS[usize::from(digit)]))
            .collect();
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for HexBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The text has no escapes, so a record in memory lends it.
        let text = <&str>::deserialize(deserializer)?;
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let (pairs, rest) = text.as_bytes().as_chunks::<2>();
        pairs
            .iter()
            .map(|&[high, low]| Some(digit(high)? << 4 | digit(low)?))
            .collect::<Option<_>>()
            .filter(|_| rest.is_empty())
            .map(Self)
            .ok_or_else(|| D::Error::custom("expected hexadecimal bytes"))
    }
}

#[cfg(test)]
#[test]
fn hexadecimal_bytes_round_trip_and_reject_other_text() {
    let bytes = HexBytes((0..=255).collect());
    let text = serde_json::to_string(&bytes).unwrap();
    assert!(text.starts_with("\"000102") && text.ends_with("feff\""));
    assert_eq!(serde_json::from_str::<HexBytes>(&text).unwrap(), bytes);
    for text in ["\"0\"", "\"0g\"", "\"0A\"", "[1]"] {
        assert!(serde_json::from_str::<HexBytes>(text).is_err(), "{text}");
    }
}
