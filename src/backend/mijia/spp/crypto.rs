use std::io;

use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use num_bigint::BigUint;
use rand::RngCore;

pub(crate) struct DhAesSession {
    key: [u8; 16],
}

impl Drop for DhAesSession {
    fn drop(&mut self) {
        self.key.fill(0);
    }
}

impl DhAesSession {
    pub(crate) fn from_server_hello(body: &[u8]) -> io::Result<(Self, Vec<u8>)> {
        if body.len() != 36 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unexpected printer DH hello size: {}", body.len()),
            ));
        }
        let g = parse_ascii_hex(trim_zero_tail(&body[0..4]))?;
        let p_bytes = &body[4..20];
        let p = parse_ascii_hex(p_bytes)?;
        let ra = parse_ascii_hex(&body[20..36])?;
        let three = BigUint::from(3u8);
        let two = BigUint::from(2u8);
        if p <= three || g == BigUint::ZERO || ra == BigUint::ZERO {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid printer DH parameters",
            ));
        }

        let mut random_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut random_bytes);
        let modulus = &p - &three;
        let random_bits = BigUint::from_bytes_be(&random_bytes);
        let exponent = (random_bits % modulus) + &two;

        let rb_hex = format!("{:016X}", g.modpow(&exponent, &p));
        let rb_ascii = &rb_hex.as_bytes()[..16];

        let shared_hex = format!("{:X}", ra.modpow(&exponent, &p));
        let mut key = [0u8; 16];
        let shared_bytes = shared_hex.as_bytes();
        let copy_len = shared_bytes.len().min(16);
        key[..copy_len].copy_from_slice(&shared_bytes[..copy_len]);

        let session = Self { key };
        let encrypted_p = session.encrypt(p_bytes);
        let mut confirm = Vec::with_capacity(32);
        confirm.extend_from_slice(rb_ascii);
        confirm.extend_from_slice(&encrypted_p[..16]);
        Ok((session, confirm))
    }

    pub(crate) fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        self.crypt(data, false)
    }

    pub(crate) fn decrypt(&self, data: &[u8]) -> Vec<u8> {
        self.crypt(data, true)
    }

    fn crypt(&self, data: &[u8], decrypt: bool) -> Vec<u8> {
        let padded_len = data.len().div_ceil(16).max(1) * 16;
        let mut buffer = vec![0u8; padded_len];
        buffer[..data.len()].copy_from_slice(data);
        let cipher = Aes128::new(GenericArray::from_slice(&self.key));
        for block in buffer.as_chunks_mut::<16>().0 {
            let block = GenericArray::from_mut_slice(block);
            if decrypt {
                cipher.decrypt_block(block);
            } else {
                cipher.encrypt_block(block);
            }
        }
        buffer
    }
}

fn parse_ascii_hex(bytes: &[u8]) -> io::Result<BigUint> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Non-ASCII DH parameter"))?
        .trim();
    BigUint::parse_bytes(text.as_bytes(), 16)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid hex DH parameter"))
}

fn trim_zero_tail(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_dh_session_and_aes_ecb() {
        let server_hello = b"2\0\0\0E6969D3D495BE32C2BD567C884C0C638";
        let (session, confirm) = DhAesSession::from_server_hello(server_hello).unwrap();
        assert_eq!(confirm.len(), 32);
        let decrypted_p = session.decrypt(&confirm[16..32]);
        assert_eq!(&decrypted_p[..16], &server_hello[4..20]);

        let sample = br#"{"method":"get_prop","id":1,"params":["device_info"]}"#;
        let cipher = session.encrypt(sample);
        assert_eq!(cipher.len() % 16, 0);
        let plain = session.decrypt(&cipher);
        assert!(plain.starts_with(sample));
    }
}
