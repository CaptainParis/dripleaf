#![doc = include_str!("../README.md")]

pub mod offline;
#[cfg(feature = "signing")]
pub mod signing;

use aes::{
    Aes128,
    cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, inout::InOutBuf},
};
use rand::{TryRng, rngs::SysRng};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha1::{Digest, Sha1};

fn generate_secret_key() -> [u8; 16] {
    let mut key = [0u8; 16];
    SysRng.try_fill_bytes(&mut key).unwrap();
    key
}

pub fn digest_data(server_id: &[u8], public_key: &[u8], private_key: &[u8]) -> Vec<u8> {
    let mut digest = Sha1::new();
    digest.update(server_id);
    digest.update(private_key);
    digest.update(public_key);
    digest.finalize().to_vec()
}

pub fn hex_digest(digest: &[u8]) -> String {
    // Note that the Sha1.hexdigest() method used by minecraft is non standard.
    // It doesn't match the digest method found in most programming languages
    // and libraries. It works by treating the sha1 output bytes as one large
    // integer in two's complement and then printing the integer in base 16,
    // placing a minus sign if the interpreted number is negative.

    num_bigint::BigInt::from_signed_bytes_be(digest).to_str_radix(16)
}

#[derive(Debug)]
pub struct EncryptResult {
    pub secret_key: [u8; 16],
    pub encrypted_public_key: Vec<u8>,
    pub encrypted_challenge: Vec<u8>,
}

/// The smallest server RSA modulus [`encrypt`] accepts, in bits. This is
/// Java's own minimum for RSA keys; vanilla servers use 1024 bits.
pub const MIN_RSA_MODULUS_BITS: usize = 512;

/// The largest server RSA modulus [`encrypt`] accepts, in bits.
///
/// The key comes from the server before it is authenticated, and the cost of
/// the encryption grows with the square of its size, so without a bound a
/// server could make a login burn CPU for a key of megabytes.
pub const MAX_RSA_MODULUS_BITS: usize = 8192;

/// Decodes the server's X.509 (`SubjectPublicKeyInfo`) DER public key and
/// checks its size.
///
/// The decoder itself turns down an even modulus and a public exponent that
/// is less than 2 or more than 33 bits (`RsaPublicKey::MAX_PUB_EXPONENT`), so
/// the exponent can't be used to make the encryption slow either.
fn decode_server_public_key(der: &[u8]) -> Result<RsaPublicKey, String> {
    let key = RsaPublicKey::from_public_key_der(der)
        .map_err(|e| format!("invalid server RSA public key: {e}"))?;
    let bits = key.n().bits_vartime() as usize;
    if !(MIN_RSA_MODULUS_BITS..=MAX_RSA_MODULUS_BITS).contains(&bits) {
        return Err(format!(
            "server RSA public key is {bits} bits, only \
            {MIN_RSA_MODULUS_BITS} to {MAX_RSA_MODULUS_BITS} bits are accepted"
        ));
    }
    Ok(key)
}

/// Makes a random shared secret and encrypts it and the server's `challenge`
/// with the server's public key (RSA, PKCS#1 v1.5 padding), as the answer to
/// an encryption request.
///
/// `public_key` is the DER key from the server's packet. A key that doesn't
/// decode, or whose modulus is outside of [`MIN_RSA_MODULUS_BITS`] to
/// [`MAX_RSA_MODULUS_BITS`], is an error.
pub fn encrypt(public_key: &[u8], challenge: &[u8]) -> Result<EncryptResult, String> {
    let public_key = decode_server_public_key(public_key)?;

    // On receipt of a Encryption Request from the server, the client will
    // generate a random 16-byte shared secret, to be used with the AES/CFB8
    // stream cipher.
    let secret_key = generate_secret_key();
    // let hash = hex_digest(&digest_data(server_id.as_bytes(), public_key,
    // &secret_key));

    // this.keybytes = Crypt.encryptUsingKey(publicKey, secretKey.getEncoded());
    // this.challenge = Crypt.encryptUsingKey(publicKey, arrby);
    let rsa_encrypt = |data: &[u8]| {
        public_key
            .encrypt(&mut rand::rng(), Pkcs1v15Encrypt, data)
            .map_err(|e| format!("RSA encryption failed: {e}"))
    };
    let encrypted_public_key = rsa_encrypt(&secret_key)?;
    let encrypted_challenge = rsa_encrypt(challenge)?;

    Ok(EncryptResult {
        secret_key,
        encrypted_public_key,
        encrypted_challenge,
    })
}

pub type Aes128CfbEnc = cfb8::Encryptor<Aes128>;
pub type Aes128CfbDec = cfb8::Decryptor<Aes128>;

pub fn create_cipher(key: &[u8]) -> (Aes128CfbEnc, Aes128CfbDec) {
    (
        Aes128CfbEnc::new_from_slices(key, key).unwrap(),
        Aes128CfbDec::new_from_slices(key, key).unwrap(),
    )
}

pub fn encrypt_packet(cipher: &mut Aes128CfbEnc, packet: &mut [u8]) {
    let (chunks, rest) = InOutBuf::from(packet).into_chunks();
    assert!(rest.is_empty());
    cipher.encrypt_blocks_inout(chunks);
}
pub fn decrypt_packet(cipher: &mut Aes128CfbDec, packet: &mut [u8]) {
    let (chunks, rest) = InOutBuf::from(packet).into_chunks();
    assert!(rest.is_empty());
    cipher.decrypt_blocks_inout(chunks);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match content.len() {
            len @ 0..0x80 => out.push(len as u8),
            len => {
                let be = len.to_be_bytes();
                let be = &be[be.iter().position(|&b| b != 0).unwrap()..];
                out.push(0x80 | be.len() as u8);
                out.extend_from_slice(be);
            }
        }
        out.extend_from_slice(content);
        out
    }

    /// A DER `SubjectPublicKeyInfo` for an RSA key with a (made up, odd)
    /// modulus of exactly `bits` bits and the big-endian exponent `e`.
    fn public_key_der(bits: usize, e: &[u8]) -> Vec<u8> {
        assert_eq!(bits % 8, 0);
        // a leading zero byte keeps the integer positive
        let mut n = vec![0xff; bits / 8 + 1];
        n[0] = 0;
        let key = der(0x30, &[der(0x02, &n), der(0x02, e)].concat());
        let rsa_encryption = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
        ];
        let bit_string = [&[0u8][..], &key].concat();
        der(
            0x30,
            &[der(0x30, &rsa_encryption), der(0x03, &bit_string)].concat(),
        )
    }

    const F4: &[u8] = &[1, 0, 1];

    #[test]
    fn encrypt_round_trips_with_a_vanilla_sized_key() {
        use rsa::{RsaPrivateKey, pkcs8::EncodePublicKey};

        let private = RsaPrivateKey::new(&mut rand::rng(), 1024).unwrap();
        let public_der = private.to_public_key().to_public_key_der().unwrap();
        let challenge = [1, 2, 3, 4];
        let result = encrypt(public_der.as_bytes(), &challenge).unwrap();
        // a full block each, as Java's RSA cipher makes
        assert_eq!(result.encrypted_public_key.len(), 128);
        assert_eq!(result.encrypted_challenge.len(), 128);
        assert_eq!(
            private
                .decrypt(Pkcs1v15Encrypt, &result.encrypted_public_key)
                .unwrap(),
            result.secret_key
        );
        assert_eq!(
            private
                .decrypt(Pkcs1v15Encrypt, &result.encrypted_challenge)
                .unwrap(),
            challenge
        );
    }

    #[test]
    fn encrypt_accepts_keys_within_the_size_bounds() {
        for bits in [MIN_RSA_MODULUS_BITS, 1024, MAX_RSA_MODULUS_BITS] {
            let key = decode_server_public_key(&public_key_der(bits, F4)).unwrap();
            assert_eq!(key.n().bits_vartime() as usize, bits);
            encrypt(&public_key_der(bits, F4), &[0; 4]).unwrap();
        }
    }

    #[test]
    fn encrypt_rejects_an_oversized_key() {
        // a megabyte key must be turned down without doing any RSA maths
        for bits in [MAX_RSA_MODULUS_BITS + 8, 16384, 8 << 20] {
            let started = std::time::Instant::now();
            assert!(encrypt(&public_key_der(bits, F4), &[0; 4]).is_err());
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        }
    }

    #[test]
    fn encrypt_rejects_an_undersized_key() {
        for bits in [8, 64, MIN_RSA_MODULUS_BITS - 8] {
            assert!(encrypt(&public_key_der(bits, F4), &[0; 4]).is_err());
        }
    }

    #[test]
    fn encrypt_rejects_a_huge_public_exponent() {
        // an exponent as long as the modulus would make m^e mod n slow
        let e = [0xff; 127];
        assert!(encrypt(&public_key_der(1024, &e), &[0; 4]).is_err());
        assert!(encrypt(&public_key_der(1024, &[1]), &[0; 4]).is_err());
    }

    #[test]
    fn encrypt_rejects_garbage_keys_without_panicking() {
        let valid = public_key_der(1024, F4);
        assert!(encrypt(&[], &[0; 4]).is_err());
        assert!(encrypt(&[1], &[0; 4]).is_err());
        assert!(encrypt(&[0x30, 0x00], &[0; 4]).is_err());
        for len in 0..valid.len() {
            assert!(encrypt(&valid[..len], &[0; 4]).is_err());
        }
        // a challenge that doesn't fit in the key is an error too
        assert!(encrypt(&valid, &[0; 128]).is_err());
    }

    #[test]
    fn test_generate_secret_key() {
        let key = generate_secret_key();
        assert_eq!(key.len(), 16);
    }

    #[test]
    fn test_hex_digest() {
        let digest = hex_digest(&digest_data(b"Notch", &[], &[]));
        assert_eq!(digest, "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");

        let digest = hex_digest(&digest_data(b"jeb_", &[], &[]));
        assert_eq!(digest, "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1");

        let digest = hex_digest(&digest_data(b"simon", &[], &[]));
        assert_eq!(digest, "88e16a1019277b15d58faf0541e11910eb756f6");
    }

    #[test]
    fn encode_packet_twice() {
        let mut packet = vec![0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09];
        let (mut enc_cipher, _dec_cipher) = create_cipher(b"1234567890123456");
        encrypt_packet(&mut enc_cipher, &mut packet);
        assert_eq!(packet, vec![117, 151, 183, 45, 229, 232, 43, 181, 121, 16]);
        let mut packet = vec![0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13];
        encrypt_packet(&mut enc_cipher, &mut packet);
        assert_eq!(
            packet,
            vec![185, 223, 129, 153, 173, 140, 133, 239, 59, 168]
        );
    }

    #[test]
    fn encode_packet_long() {
        let mut packet = (0..=255).collect::<Vec<u8>>();
        let (mut enc_cipher, _dec_cipher) = create_cipher(b"1234567890123456");
        encrypt_packet(&mut enc_cipher, &mut packet);
        assert_eq!(
            packet,
            vec![
                117, 151, 183, 45, 229, 232, 43, 181, 121, 16, 185, 223, 129, 153, 173, 140, 133,
                239, 59, 168, 148, 39, 97, 19, 22, 219, 78, 70, 116, 143, 21, 223, 155, 99, 201,
                62, 133, 77, 244, 152, 254, 36, 135, 147, 45, 25, 66, 236, 2, 12, 101, 39, 140, 62,
                7, 57, 19, 101, 217, 91, 142, 243, 0, 3, 100, 142, 160, 21, 219, 145, 151, 37, 11,
                30, 190, 176, 26, 90, 143, 63, 255, 188, 254, 40, 41, 92, 163, 197, 8, 8, 111, 175,
                49, 234, 82, 34, 5, 96, 162, 7, 217, 42, 77, 38, 127, 213, 207, 251, 34, 173, 34,
                132, 23, 12, 118, 59, 51, 216, 173, 199, 137, 95, 132, 222, 243, 195, 81, 60, 205,
                52, 65, 209, 125, 137, 5, 52, 219, 165, 248, 35, 173, 57, 200, 182, 162, 148, 70,
                62, 102, 21, 220, 158, 71, 98, 47, 231, 196, 58, 8, 70, 160, 177, 159, 50, 20, 187,
                31, 249, 68, 26, 142, 171, 239, 193, 10, 174, 14, 80, 238, 114, 124, 185, 253, 246,
                47, 67, 37, 69, 70, 9, 69, 135, 13, 195, 253, 8, 241, 175, 170, 75, 231, 7, 92, 18,
                38, 132, 65, 146, 202, 130, 238, 224, 30, 113, 168, 241, 159, 131, 238, 67, 1, 244,
                74, 172, 86, 95, 192, 236, 198, 188, 81, 67, 49, 230, 166, 52, 224, 238, 11, 252,
                0, 179, 56, 209, 231, 62, 146, 106, 18, 217, 138, 89, 110, 240, 255, 192
            ]
        );
    }

    #[test]
    fn encode_decode_packet() {
        let mut packet = vec![0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09];
        let (mut enc_cipher, mut dec_cipher) = create_cipher(b"1234567890123456");
        encrypt_packet(&mut enc_cipher, &mut packet);
        decrypt_packet(&mut dec_cipher, &mut packet);
        assert_eq!(
            packet,
            vec![0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09]
        );
    }
}
