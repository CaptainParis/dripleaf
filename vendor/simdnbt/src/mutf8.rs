//! The string representation used in NBT.

use std::{
    borrow::{Borrow, Cow},
    fmt, mem,
    ops::Deref,
    simd::prelude::*,
};

use simd_cesu8::mutf8;

/// A MUTF-8 string slice. This is how strings are represented internally in
/// NBT.
#[derive(Eq, PartialEq)]
pub struct Mutf8Str {
    pub(crate) slice: [u8],
}
/// An owned MUTF-8 string.
#[derive(Eq, PartialEq, Clone, Default)]
pub struct Mutf8String {
    pub(crate) vec: Vec<u8>,
}

#[inline]
fn is_plain_ascii(slice: &[u8]) -> bool {
    let mut is_plain_ascii = true;
    let (chunks_32_exact, mut remainder) = slice.as_chunks::<32>();
    if remainder.len() > 16 {
        let chunk;
        // network-safe: remainder.len() > 16 checked above
        (chunk, remainder) = remainder.split_first_chunk::<16>().unwrap();
        let mask = u8x16::splat(0b10000000);
        let zero = u8x16::splat(0);
        let simd = u8x16::from_array(*chunk);
        let masked = simd & mask;
        if masked != zero {
            is_plain_ascii = false;
        }
    }
    if remainder.len() > 8 {
        let chunk;
        // network-safe: remainder.len() > 8 checked above
        (chunk, remainder) = remainder.split_first_chunk::<8>().unwrap();
        let mask = u8x8::splat(0b10000000);
        let zero = u8x8::splat(0);
        let simd = u8x8::from_array(*chunk);
        let masked = simd & mask;
        if masked != zero {
            is_plain_ascii = false;
        }
    }
    if remainder.len() > 4 {
        let chunk;
        // network-safe: remainder.len() > 4 checked above
        (chunk, remainder) = remainder.split_first_chunk::<4>().unwrap();
        let mask = u8x4::splat(0b10000000);
        let zero = u8x4::splat(0);
        let simd = u8x4::from_array(*chunk);
        let masked = simd & mask;
        if masked != zero {
            is_plain_ascii = false;
        }
    }
    for &byte in remainder {
        if byte & 0b10000000 != 0 {
            is_plain_ascii = false;
        }
    }

    for &chunk in chunks_32_exact {
        let mask = u8x32::splat(0b10000000);
        let zero = u8x32::splat(0);
        let simd = u8x32::from_array(chunk);
        let masked = simd & mask;
        if masked != zero {
            is_plain_ascii = false;
        }
    }

    is_plain_ascii
}

/// Decode MUTF-8 into the UTF-8 string that it stands for, with the result
/// of [`mutf8::decode`].
///
/// Data that is UTF-8 as it is keeps its buffer. Only data that isn't (an
/// encoded null character, a surrogate pair, or what isn't MUTF-8 either and
/// is the error) goes through the decoder, into a new buffer.
fn decode_owned(vec: Vec<u8>) -> Result<String, simd_cesu8::DecodingError> {
    match String::from_utf8(vec) {
        Ok(string) => Ok(string),
        Err(error) => mutf8::decode(error.as_bytes()).map(Cow::into_owned),
    }
}

impl Mutf8Str {
    // we can't implement FromStr on Cow<Mutf8Str>
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn from_str(s: &str) -> Cow<'_, Mutf8Str> {
        match mutf8::encode(s) {
            Cow::Borrowed(slice) => Cow::Borrowed(Mutf8Str::from_slice(slice)),
            Cow::Owned(vec) => Cow::Owned(Mutf8String { vec }),
        }
    }

    /// Try to convert this MUTF-8 string into a UTF-8 string. If the data isn't
    /// valid MUTF-8, it'll return an empty string without erroring.
    #[inline]
    pub fn to_str(&self) -> Cow<'_, str> {
        // fast check to skip if none of the bytes have the top bit set.
        // note that this allows some valid utf8 but invalid mutf8 through as
        // null bytes aren't allowed in mutf8.
        if is_plain_ascii(&self.slice) {
            // SAFETY: Plain ASCII is always valid UTF-8.
            unsafe { Cow::Borrowed(std::str::from_utf8_unchecked(&self.slice)) }
        } else {
            // we use the non-strict variant as it's apparently significantly
            // faster and our is_plain_ascii check makes it non-strict already
            // anyways.
            mutf8::decode(&self.slice).unwrap_or_default()
        }
    }

    #[inline]
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        mutf8::decode_lossy(&self.slice)
    }

    /// Convert a slice of bytes into a Mutf8Str. This is safe because it's only
    /// checked to be valid MUTF-8 while being converted to UTF-8.
    #[inline]
    pub fn from_slice(slice: &[u8]) -> &Mutf8Str {
        // SAFETY: &[u8] and &Mutf8Str are the same layout.
        unsafe { mem::transmute::<&[u8], &Mutf8Str>(slice) }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slice.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slice.is_empty()
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.slice
    }
}

impl fmt::Display for Mutf8Str {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_str())
    }
}

impl fmt::Debug for Mutf8Str {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("m")?;
        fmt::Debug::fmt(&self.to_str(), f)
    }
}

impl fmt::Debug for Mutf8String {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("m")?;
        fmt::Debug::fmt(&self.to_str(), f)
    }
}

impl ToOwned for Mutf8Str {
    type Owned = Mutf8String;

    #[inline]
    fn to_owned(&self) -> Self::Owned {
        Mutf8String {
            vec: self.slice.to_vec(),
        }
    }
}
impl Borrow<Mutf8Str> for Mutf8String {
    #[inline]
    fn borrow(&self) -> &Mutf8Str {
        self.as_str()
    }
}

impl Mutf8String {
    pub fn new() -> Self {
        Self { vec: Vec::new() }
    }

    #[inline]
    pub fn as_str(&self) -> &Mutf8Str {
        Mutf8Str::from_slice(self.vec.as_slice())
    }

    /// Convert this MUTF-8 string into a UTF-8 string. If the data isn't
    /// valid MUTF-8, it'll return an empty string without erroring.
    #[inline]
    pub fn into_string(self) -> String {
        if is_plain_ascii(&self.vec) {
            // SAFETY: &[u8] and &str are the same layout.
            unsafe { String::from_utf8_unchecked(self.vec) }
        } else {
            decode_owned(self.vec).unwrap_or_default()
        }
    }

    /// Try to convert this MUTF-8 string into a UTF-8 string.
    #[inline]
    pub fn try_into_string(self) -> Result<String, simd_cesu8::DecodingError> {
        if is_plain_ascii(&self.vec) {
            // SAFETY: &[u8] and &str are the same layout.
            Ok(unsafe { String::from_utf8_unchecked(self.vec) })
        } else {
            decode_owned(self.vec)
        }
    }

    /// Convert a UTF-8 string into a MUTF-8 string. The string's buffer is
    /// kept if it's the same in MUTF-8, which it is unless it has a null
    /// character or one outside of the Basic Multilingual Plane.
    #[inline]
    pub fn from_string(s: String) -> Mutf8String {
        let encoded = match mutf8::encode(&s) {
            // the bytes of `s` itself
            Cow::Borrowed(_) => None,
            Cow::Owned(vec) => Some(vec),
        };
        Self::from_vec(encoded.unwrap_or_else(|| s.into_bytes()))
    }

    #[inline]
    pub fn from_vec(vec: Vec<u8>) -> Mutf8String {
        Self { vec }
    }
}
impl Deref for Mutf8String {
    type Target = Mutf8Str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl From<String> for Mutf8String {
    #[inline]
    fn from(s: String) -> Self {
        Self::from_string(s)
    }
}
impl From<&str> for Mutf8String {
    #[inline]
    fn from(s: &str) -> Self {
        // one copy, into the Mutf8String: `s` as it is, or encoded
        Mutf8Str::from_str(s).into_owned()
    }
}

impl Default for &Mutf8Str {
    #[inline]
    fn default() -> Self {
        Mutf8Str::from_slice(&[])
    }
}

impl From<&Mutf8Str> for Mutf8String {
    #[inline]
    fn from(s: &Mutf8Str) -> Self {
        s.to_owned()
    }
}

impl From<&Mutf8Str> for String {
    #[inline]
    fn from(s: &Mutf8Str) -> Self {
        s.to_str().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use simd_cesu8::mutf8;

    use crate::mutf8::{Mutf8Str, Mutf8String};

    /// Strings that are the same in MUTF-8, and strings that aren't (a null
    /// character, characters outside of the Basic Multilingual Plane).
    const SAME_IN_MUTF8: [&str; 5] = ["", "a", "Hello, world!", "h\u{e9}llo \u{20ac}", "\u{ffff}"];
    const NOT_SAME_IN_MUTF8: [&str; 5] = [
        "\0",
        "a\0b",
        "\u{10401}",
        "smile \u{1f600}!",
        "\u{20ac}\0\u{10ffff}",
    ];

    #[test]
    fn owned_from_str_and_string_encode_alike() {
        for s in SAME_IN_MUTF8.into_iter().chain(NOT_SAME_IN_MUTF8) {
            let expected = mutf8::encode(s);
            assert_eq!(Mutf8String::from(s).as_bytes(), &*expected, "{s:?}");
            assert_eq!(
                Mutf8String::from(s.to_owned()).as_bytes(),
                &*expected,
                "{s:?}"
            );
            assert_eq!(
                Mutf8String::from_string(s.to_owned()).as_bytes(),
                &*expected,
                "{s:?}"
            );
            assert_eq!(Mutf8Str::from_str(s).as_bytes(), &*expected, "{s:?}");
            // and back
            assert_eq!(Mutf8String::from(s).into_string(), s);
            assert_eq!(Mutf8String::from(s).try_into_string().unwrap(), s);
        }
        // the encodings of the ones that change
        assert_eq!(
            Mutf8String::from("a\0b").as_bytes(),
            [b'a', 0xc0, 0x80, b'b']
        );
        assert_eq!(
            Mutf8String::from("\u{10401}".to_owned()).as_bytes(),
            [0xed, 0xa0, 0x81, 0xed, 0xb0, 0x81]
        );
    }

    #[test]
    fn from_string_keeps_the_buffer_when_it_can() {
        for s in SAME_IN_MUTF8 {
            let string = s.to_owned();
            let ptr = string.as_ptr();
            let mutf8_string = Mutf8String::from_string(string);
            assert_eq!(mutf8_string.as_bytes().as_ptr(), ptr, "{s:?}");
            // and so does the way back
            let string = mutf8_string.into_string();
            assert_eq!(string.as_ptr(), ptr, "{s:?}");
            let string = Mutf8String::from_string(string).try_into_string().unwrap();
            assert_eq!(string.as_ptr(), ptr, "{s:?}");
            assert_eq!(string, s);
        }
    }

    /// `into_string` and `try_into_string` give what decoding the bytes
    /// gives, for bytes that are and that aren't MUTF-8.
    #[test]
    fn into_string_decodes_like_to_str() {
        fn check(bytes: &[u8]) {
            let owned = Mutf8String::from_vec(bytes.to_vec());
            let expected = Mutf8Str::from_slice(bytes).to_str();
            assert_eq!(owned.clone().into_string(), expected, "{bytes:x?}");

            let strict = owned.try_into_string();
            if bytes.is_ascii() {
                // plain ASCII is taken as it is, null bytes too
                assert_eq!(strict.unwrap().as_bytes(), bytes);
            } else {
                let decoded = mutf8::decode(bytes).map(Cow::into_owned);
                assert_eq!(strict.is_ok(), decoded.is_ok(), "{bytes:x?}");
                assert_eq!(strict.unwrap_or_default(), decoded.unwrap_or_default());
            }
        }

        let cases: [&[u8]; 14] = [
            b"",
            b"plain ascii",
            b"a\0b",
            "h\u{e9}llo \u{20ac}".as_bytes(),
            // an encoded null character, and a surrogate pair
            &[b'a', 0xc0, 0x80, b'b'],
            &[0xed, 0xa0, 0x81, 0xed, 0xb0, 0x81],
            // UTF-8 that isn't MUTF-8 (4 bytes for one character) is taken as it is
            "\u{1f600}".as_bytes(),
            // neither
            &[0xff],
            &[b'a', 0x80],
            &[0xc3],
            &[0xe2, 0x82],
            &[0xed, 0xa0, 0x81],
            &[0xc0, 0x80, 0xff],
            &[0xf0, 0x9f, 0x98],
        ];
        for bytes in cases {
            check(bytes);
        }
        assert_eq!(Mutf8String::from_vec(vec![0xff]).into_string(), "");
        assert!(Mutf8String::from_vec(vec![0xff]).try_into_string().is_err());
        assert_eq!(
            Mutf8String::from_vec(vec![b'a', 0xc0, 0x80]).into_string(),
            "a\0"
        );

        // short strings of the bytes that UTF-8 and MUTF-8 sequences are made of
        let alphabet = [
            0x00, b'a', 0x7f, 0x80, 0x81, 0xa0, 0xa9, 0xac, 0xb0, 0xbf, 0xc0, 0xc3, 0xe2, 0x82,
            0xed, 0xf0, 0x9f, 0x98, 0xff,
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..20_000 {
            let len = next() % 9;
            let bytes = (0..len)
                .map(|_| alphabet[next() as usize % alphabet.len()])
                .collect::<Vec<u8>>();
            check(&bytes);
        }
    }

    #[test]
    fn same_as_utf8() {
        let str = "Hello, world!";
        // 16-bit Unicode characters are the same in UTF-8 and MUTF-8:
        assert_eq!(
            Mutf8Str::from_str(str),
            Cow::Borrowed(Mutf8Str::from_slice(str.as_bytes()))
        );
        assert_eq!(Mutf8Str::from_str(str).to_str(), Cow::Borrowed(str));
    }

    #[test]
    fn surrogate_pairs() {
        let str = "\u{10401}";
        let mutf8_data = &[0xED, 0xA0, 0x81, 0xED, 0xB0, 0x81];
        // 'mutf8_data' is a byte slice containing a 6-byte surrogate pair which
        // becomes a 4-byte UTF-8 character.
        assert_eq!(
            Mutf8Str::from_slice(mutf8_data).to_str(),
            Cow::Borrowed(str)
        );
    }

    #[test]
    fn null_bytes() {
        let str = "\0";
        let mutf8_data = vec![0xC0, 0x80];
        // 'str' is a null character which becomes a two-byte MUTF-8 representation.
        assert_eq!(
            Mutf8Str::from_slice(&mutf8_data).to_str(),
            Cow::Borrowed(str)
        );
    }
}
