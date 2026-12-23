// SPDX-License-Identifier: Apache-2.0

use base64::{engine::general_purpose::STANDARD, Engine as _};
use munarium_matrix_docsource::{DocError, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileHashes {
    quick_xor_hash: Option<String>,
    sha256_hash: Option<String>,
}

impl FileHashes {
    pub(crate) fn verify(&self, bytes: &[u8]) -> Result<()> {
        if let Some(hash) = &self.quick_xor_hash {
            let reported = STANDARD
                .decode(hash)
                .map_err(|_| DocError::VersionChanged)?;
            if reported != quick_xor_hash(bytes) {
                return Err(DocError::VersionChanged);
            }
        }
        if let Some(hash) = &self.sha256_hash {
            let reported = hex::decode(hash).map_err(|_| DocError::VersionChanged)?;
            if reported.as_slice() != &Sha256::digest(bytes)[..] {
                return Err(DocError::VersionChanged);
            }
        }
        Ok(())
    }
}

fn quick_xor_hash(bytes: &[u8]) -> [u8; 20] {
    // Graph's QuickXorHash rotates by 11 bits for each byte in a 160-bit
    // accumulator, then XORs the length into its last eight bytes.
    let mut result = [0; 20];
    let mut offset = 0;
    for &byte in bytes {
        let (index, shift) = (offset / 8, offset % 8);
        result[index] ^= byte << shift;
        if shift != 0 {
            result[(index + 1) % result.len()] ^= byte >> (8 - shift);
        }
        offset = (offset + 11) % 160;
    }
    for (target, length_byte) in result[12..]
        .iter_mut()
        .zip((bytes.len() as u64).to_le_bytes())
    {
        *target ^= length_byte;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_xor_wraps_at_160_bits_and_includes_the_length() {
        let input: Vec<_> = (0..64).collect();
        assert_eq!(
            STANDARD.encode(quick_xor_hash(&input)),
            "IIWmsFix98Vepry6EWIWXogPBG4="
        );
    }
}
