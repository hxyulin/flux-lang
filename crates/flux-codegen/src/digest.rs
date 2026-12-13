//! SHA-256 identities for symbols and machine-code units.

use sha2::{Digest, Sha256};

/// The same value as `flux_hir::flib::digest`, which takes no dependencies so
/// that flux can compile `flux-hir` on its own. This one uses the CPU's SHA-256
/// instructions.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// [`digest`] of structured data written in pieces, without formatting text.
#[derive(Default)]
pub(crate) struct ShaHasher(Sha256);

impl ShaHasher {
    #[inline]
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    #[inline]
    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) {
        self.0.update((bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
    }

    #[inline]
    pub(crate) fn write_str(&mut self, text: &str) {
        self.write_bytes(text.as_bytes());
    }

    #[inline]
    pub(crate) fn write_bool(&mut self, value: bool) {
        self.0.update([u8::from(value)]);
    }

    #[inline]
    pub(crate) fn finish_digest(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl std::hash::Hasher for ShaHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let digest: [u8; 32] = self.0.clone().finalize().into();
        u64::from_le_bytes(digest[..8].try_into().expect("eight bytes"))
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn digests_agree() {
        for len in [0, 1, 55, 56, 64, 1000] {
            let bytes = vec![7; len];
            assert_eq!(super::digest(&bytes), flux_hir::flib::digest(&bytes));
        }
    }
}
