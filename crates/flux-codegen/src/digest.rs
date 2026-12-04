//! SHA-256 identities for symbols and machine-code units.

use sha2::{Digest, Sha256};

/// The same value as `flux_hir::flib::digest`, which takes no dependencies so
/// that flux can compile `flux-hir` on its own. This one uses the CPU's SHA-256
/// instructions.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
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
