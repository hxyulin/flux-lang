//! A negative lookup over the authenticated HIR bytes of a checked graph.

const BITS: usize = 1 << 23;
const CHUNK: usize = 8;

pub(super) struct NameFilter(Box<[u64]>);

impl NameFilter {
    pub(super) fn new() -> Self {
        Self(vec![0; BITS / 64].into_boxed_slice())
    }

    /// A name can only occur if all its overlapping byte chunks occur.
    /// Hash collisions can require an archive scan.
    pub(super) fn proves_absent(&self, name: &[u8]) -> bool {
        name.iter().all(|&byte| identifier_byte(byte))
            && name.array_windows::<CHUNK>().any(|chunk| {
                let (word, mask) = bit(chunk);
                self.0[word] & mask == 0
            })
    }

    pub(super) fn insert(&mut self, bytes: &[u8]) {
        for run in bytes.split(|&byte| !identifier_byte(byte)) {
            for chunk in run.array_windows::<CHUNK>() {
                let (word, mask) = bit(chunk);
                self.0[word] |= mask;
            }
        }
    }

    pub(super) fn merge(&mut self, other: Self) {
        for (word, &other) in self.0.iter_mut().zip(other.0.iter()) {
            *word |= other;
        }
    }
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn bit(chunk: &[u8; CHUNK]) -> (usize, u64) {
    let hash = u64::from_le_bytes(*chunk).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let index = (hash >> (u64::BITS - BITS.ilog2())) as usize;
    (index / 64, 1 << (index % 64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binary_record_can_contain_a_name_inside_a_longer_run() {
        let mut graph = NameFilter::new();
        let mut archive = NameFilter::new();
        archive.insert(b"\x13some__old_exported_name17\x05elsewhere");
        graph.merge(archive);
        assert!(!graph.proves_absent(b"old_exported_name"));
        assert!(!graph.proves_absent(b"sub"));
        assert!(!graph.proves_absent("éclair".as_bytes()));
        assert!(graph.proves_absent(b"unpublished_probe"));
    }
}
