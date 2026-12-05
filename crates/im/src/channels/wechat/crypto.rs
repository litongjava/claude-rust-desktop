//! AES-128-ECB + PKCS#7 encryption/decryption and iLink key-encoding helpers.
//!
//! Critical protocol invariants (verified against `dsh-wechat/packages/core/src/crypto.ts`):
//! 1. `getuploadurl.aeskey` is 32-char lowercase hex of the 16-byte key.
//! 2. Outbound `CDNMedia.aes_key` MUST be `base64(utf8(hex(key)))` (44 chars),
//!    NOT `base64(raw_16_bytes)` (24 chars) — sending raw base64 renders as a
//!    broken grey box on WeChat clients.
//! 3. Inbound decryption must accept all 3 formats:
//!    - 32-char hex string (e.g. `image_item.aeskey`)
//!    - base64 of 16 raw bytes
//!    - base64 of 32-char ASCII hex

use crate::{ImError, ImResult};
use aes::Aes128;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyInit};
use rand::RngCore;

type Aes128EcbEnc = ecb::Encryptor<Aes128>;
type Aes128EcbDec = ecb::Decryptor<Aes128>;

/// Generate a random 16-byte AES-128 key.
pub fn generate_aes_key() -> [u8; 16] {
    let mut key = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut key);
    key
}

/// Ciphertext size after AES-128-ECB + PKCS#7 padding.
pub fn padded_size(raw_size: usize) -> usize {
    ((raw_size + 1).div_ceil(16)) * 16
}

/// Lowercase 32-char hex representation for `getuploadurl.aeskey`.
pub fn aes_key_to_hex(key: &[u8; 16]) -> String {
    hex::encode(key)
}

/// Double-encoded `base64(utf8(hex(key)))` (44 chars) required for outbound `CDNMedia.aes_key`.
pub fn encode_outbound_media_aes_key(key: &[u8; 16]) -> String {
    let hex_str = hex::encode(key);
    BASE64.encode(hex_str.as_bytes())
}

/// Parse an inbound AES key from any of the 3 formats emitted by WeChat iLink.
pub fn parse_inbound_aes_key(raw: &str) -> ImResult<[u8; 16]> {
    let trimmed = raw.trim();
    // Format 1: 32-char hex string directly
    if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(trimmed)
            .map_err(|e| ImError::Protocol(format!("invalid hex aes key: {e}")))?;
        return bytes
            .try_into()
            .map_err(|_| ImError::Protocol("hex aes key must be 16 bytes".into()));
    }

    // Format 2 & 3: base64(16 raw bytes) OR base64(32 ASCII hex chars)
    let decoded = BASE64
        .decode(trimmed)
        .map_err(|e| ImError::Protocol(format!("invalid base64 aes key: {e}")))?;
    if decoded.len() == 16 {
        let arr: [u8; 16] = decoded
            .try_into()
            .map_err(|_| ImError::Protocol("aes key length mismatch".into()))?;
        return Ok(arr);
    }
    if decoded.len() == 32 && decoded.iter().all(|b| b.is_ascii_hexdigit()) {
        let hex_str = std::str::from_utf8(&decoded)
            .map_err(|e| ImError::Protocol(format!("non-utf8 ascii hex key: {e}")))?;
        let bytes = hex::decode(hex_str)
            .map_err(|e| ImError::Protocol(format!("invalid nested hex aes key: {e}")))?;
        return bytes
            .try_into()
            .map_err(|_| ImError::Protocol("nested hex aes key must be 16 bytes".into()));
    }

    Err(ImError::Protocol(format!(
        "unrecognized inbound aes key format (decoded len={})",
        decoded.len()
    )))
}

/// Encrypt plaintext with AES-128-ECB + PKCS#7 padding.
pub fn encrypt_aes_ecb(plaintext: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let out_len = padded_size(plaintext.len());
    let mut buf = vec![0u8; out_len];
    buf[..plaintext.len()].copy_from_slice(plaintext);
    let enc = Aes128EcbEnc::new(key.into());
    let ct = enc
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
        .expect("buffer sized via padded_size");
    ct.to_vec()
}

/// Decrypt AES-128-ECB + PKCS#7 ciphertext.
pub fn decrypt_aes_ecb(ciphertext: &[u8], key: &[u8; 16]) -> ImResult<Vec<u8>> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err(ImError::Protocol(format!(
            "invalid AES-ECB ciphertext length: {}",
            ciphertext.len()
        )));
    }
    let mut buf = ciphertext.to_vec();
    let dec = Aes128EcbDec::new(key.into());
    let pt = dec
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|e| ImError::Protocol(format!("AES-ECB PKCS#7 decrypt failed: {e}")))?;
    Ok(pt.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_key_is_44_char_base64_of_hex_and_roundtrips_all_3_formats() {
        let key: [u8; 16] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ];
        let hex_k = aes_key_to_hex(&key);
        assert_eq!(hex_k, "0123456789abcdeffedcba9876543210");

        let outbound = encode_outbound_media_aes_key(&key);
        assert_eq!(outbound.len(), 44);
        assert_eq!(parse_inbound_aes_key(&outbound).unwrap(), key);
        assert_eq!(parse_inbound_aes_key(&hex_k).unwrap(), key);

        let raw_b64 = BASE64.encode(key);
        assert_eq!(raw_b64.len(), 24);
        assert_eq!(parse_inbound_aes_key(&raw_b64).unwrap(), key);
    }

    #[test]
    fn aes_ecb_roundtrip_and_padded_size() {
        assert_eq!(padded_size(0), 16);
        assert_eq!(padded_size(15), 16);
        assert_eq!(padded_size(16), 32);
        assert_eq!(padded_size(17), 32);

        let key = generate_aes_key();
        for payload in [b"".as_slice(), b"hello wechat", b"0123456789abcdef"] {
            let ct = encrypt_aes_ecb(payload, &key);
            assert_eq!(ct.len(), padded_size(payload.len()));
            let pt = decrypt_aes_ecb(&ct, &key).unwrap();
            assert_eq!(pt, payload);
        }
    }
}
