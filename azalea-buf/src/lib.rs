#![doc = include_str!("../README.md")]
#![feature(min_specialization)]
#![feature(array_try_from_fn)]
// this is necessary for thiserror backtraces
#![feature(error_generic_member_access)]

extern crate self as azalea_buf;

mod definitions;
pub mod impls;
pub mod limits;
pub mod nbt;
mod serializable_uuid;

pub use azalea_buf_macros::*;
pub use definitions::*;
pub use impls::*;
pub use serializable_uuid::*;

// const DEFAULT_NBT_QUOTA: u32 = 2097152;
const MAX_STRING_LENGTH: u32 = 32767;
// const MAX_COMPONENT_STRING_LENGTH: u32 = 262144;

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, io::Cursor};

    use super::*;

    /// Shared bytes have the wire form of boxed bytes, and a length that
    /// runs past the buffer is an error.
    #[test]
    fn shared_bytes_read_and_write_as_boxed_bytes() {
        use std::sync::Arc;

        let data: Arc<[u8]> = (0..=255u8).cycle().take(3000).collect();
        let mut buf = Vec::new();
        data.azalea_write(&mut buf).unwrap();
        let mut boxed = Vec::new();
        Box::<[u8]>::from(&*data).azalea_write(&mut boxed).unwrap();
        assert_eq!(buf, boxed);

        let mut cursor = Cursor::new(buf.as_slice());
        assert_eq!(Arc::<[u8]>::azalea_read(&mut cursor).unwrap(), data);
        assert_eq!(cursor.position(), buf.len() as u64);

        let mut cursor = Cursor::new(&buf[..buf.len() - 1]);
        assert!(Arc::<[u8]>::azalea_read(&mut cursor).is_err());
        let empty = Arc::<[u8]>::azalea_read(&mut Cursor::new(&[0u8][..])).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn test_boxed_bytes() {
        let data: Box<[u8]> = (0..=255u8).cycle().take(3000).collect();
        let mut buf = Vec::new();
        data.azalea_write(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf.as_slice());
        assert_eq!(Box::<[u8]>::azalea_read(&mut cursor).unwrap(), data);
        assert_eq!(cursor.position(), buf.len() as u64);

        let truncated = &buf[..buf.len() - 1];
        assert!(Box::<[u8]>::azalea_read(&mut Cursor::new(truncated)).is_err());
    }

    /// A compound is written as the compound tag that it is read from,
    /// without being cloned into a tag first.
    #[test]
    fn test_nbt_compound_write_is_the_tag_write() {
        use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

        let mut inner = NbtCompound::new();
        inner.insert("text", "hello");
        inner.insert("bold", 1i8);
        let mut nested = NbtCompound::new();
        nested.insert("", 5i32);
        nested.insert("inner", inner.clone());
        nested.insert(
            "list",
            NbtList::Compound(vec![inner.clone(), NbtCompound::new()]),
        );
        nested.insert("longs", NbtTag::LongArray(vec![1, -1, i64::MAX]));
        nested.insert("null and astral", "\0\u{1f600}");

        for compound in [NbtCompound::new(), inner, nested] {
            let mut expected = Vec::new();
            NbtTag::Compound(compound.clone())
                .azalea_write(&mut expected)
                .unwrap();

            let mut written = Vec::new();
            compound.azalea_write(&mut written).unwrap();
            assert_eq!(written, expected);
            assert_eq!(written.first(), Some(&10));

            let mut cursor = Cursor::new(written.as_slice());
            assert_eq!(NbtCompound::azalea_read(&mut cursor).unwrap(), compound);
            assert_eq!(cursor.position(), written.len() as u64);
        }
    }

    #[test]
    fn test_arrays() {
        let data = [0, 1, 0, 2, 0xff, 0xfe];
        let mut cursor = Cursor::new(&data[..]);
        assert_eq!(
            <[u16; 3]>::azalea_read(&mut cursor).unwrap(),
            [1, 2, 0xfffe]
        );
        assert_eq!(cursor.position(), 6);
        let mut written = Vec::new();
        [1u16, 2, 0xfffe].azalea_write(&mut written).unwrap();
        assert_eq!(written, data);

        // elements that own something, and an error after some were read
        let strings = ["a".to_owned(), "bc".to_owned(), String::new()];
        let mut written = Vec::new();
        strings.azalea_write(&mut written).unwrap();
        assert_eq!(written, [1, b'a', 2, b'b', b'c', 0]);
        assert_eq!(
            <[String; 3]>::azalea_read(&mut Cursor::new(&written[..])).unwrap(),
            strings
        );
        for len in 0..written.len() {
            let mut cursor = Cursor::new(&written[..len]);
            assert!(<[String; 3]>::azalea_read(&mut cursor).is_err(), "{len}");
        }

        // nothing to read
        let mut cursor = Cursor::new(&data[..]);
        assert_eq!(<[u16; 0]>::azalea_read(&mut cursor).unwrap(), [0u16; 0]);
        assert_eq!(<[(); 3]>::azalea_read(&mut cursor).unwrap(), [(); 3]);
        assert_eq!(<[u8; 0]>::azalea_read(&mut cursor).unwrap(), [0u8; 0]);
        assert_eq!(cursor.position(), 0);
        assert_eq!(
            <[u8; 0]>::azalea_read(&mut Cursor::new(&[][..])).unwrap(),
            [0u8; 0]
        );

        assert_eq!(<[u8; 7]>::MIN_ENCODED_SIZE, 7);
        assert_eq!(<[u16; 7]>::MIN_ENCODED_SIZE, 14);
    }

    /// A byte array is read and written in one piece, with the result that
    /// one byte at a time has: the bytes, or the error and where the cursor
    /// is after it.
    #[test]
    fn test_byte_arrays_are_bytes_one_at_a_time() {
        fn one_at_a_time<const N: usize>(buf: &mut Cursor<&[u8]>) -> Result<[u8; N], BufReadError> {
            let mut bytes = [0; N];
            for byte in &mut bytes {
                *byte = u8::azalea_read(buf)?;
            }
            Ok(bytes)
        }
        fn outcome<const N: usize>(
            data: &[u8],
            start: u64,
            read: impl Fn(&mut Cursor<&[u8]>) -> Result<[u8; N], BufReadError>,
        ) -> (Result<[u8; N], String>, u64) {
            let mut cursor = Cursor::new(data);
            cursor.set_position(start);
            let result = read(&mut cursor).map_err(|e| match e {
                BufReadError::Io { source } => format!("io: {:?}: {source}", source.kind()),
                e => format!("not an io error: {e}"),
            });
            (result, cursor.position())
        }
        fn check<const N: usize>(data: &[u8]) {
            for len in 0..=data.len() {
                for start in 0..=len as u64 + 1 {
                    let expected = outcome::<N>(&data[..len], start, one_at_a_time);
                    let actual = outcome::<N>(&data[..len], start, <[u8; N]>::azalea_read);
                    assert_eq!(actual, expected, "N = {N}, {len} bytes from {start}");
                    assert_eq!(actual.0.is_ok(), start as usize + N <= len);
                }
            }
        }

        let data = (1..=40u8).collect::<Vec<u8>>();
        check::<1>(&data);
        check::<2>(&data);
        check::<16>(&data);
        check::<33>(&data);
        check::<40>(&data);
        check::<41>(&data);

        let (result, position) = outcome::<4>(&data[..3], 1, <[u8; 4]>::azalea_read);
        assert!(result.unwrap_err().starts_with("io: UnexpectedEof"));
        assert_eq!(position, 3);

        let bytes: [u8; 40] = data.clone().try_into().unwrap();
        let mut written = Vec::new();
        bytes.azalea_write(&mut written).unwrap();
        assert_eq!(written, data);
        let mut written = vec![0xaa];
        [0u8; 0].azalea_write(&mut written).unwrap();
        [7u8].azalea_write(&mut written).unwrap();
        assert_eq!(written, [0xaa, 7]);
    }

    #[test]
    fn test_write_varint() {
        let mut buf = Vec::new();
        0.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![0]);

        let mut buf = Vec::new();
        1.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![1]);

        let mut buf = Vec::new();
        2.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![2]);

        let mut buf = Vec::new();
        127.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![127]);

        let mut buf = Vec::new();
        128.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![128, 1]);

        let mut buf = Vec::new();
        255.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![255, 1]);

        let mut buf = Vec::new();
        25565.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![221, 199, 1]);

        let mut buf = Vec::new();
        2097151.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![255, 255, 127]);

        let mut buf = Vec::new();
        2147483647.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![255, 255, 255, 255, 7]);

        let mut buf = Vec::new();
        (-1).azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![255, 255, 255, 255, 15]);

        let mut buf = Vec::new();
        (-2147483648).azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![128, 128, 128, 128, 8]);
    }

    #[test]
    fn test_read_varint() {
        // let buf = &mut &vec![0][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 0);
        let buf = vec![0];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 0);

        // let buf = &mut &vec![1][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 1);
        let buf = vec![1];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 1);

        // let buf = &mut &vec![2][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 2);
        let buf = vec![2];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 2);

        // let buf = &mut &vec![127][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 127);
        let buf = vec![127];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 127);

        // let buf = &mut &vec![128, 1][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 128);
        let buf = vec![128, 1];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 128);

        // let buf = &mut &vec![255, 1][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 255);
        let buf = vec![255, 1];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 255);

        // let buf = &mut &vec![221, 199, 1][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 25565);
        let buf = vec![221, 199, 1];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 25565);

        // let buf = &mut &vec![255, 255, 127][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 2097151);
        let buf = vec![255, 255, 127];
        assert_eq!(
            i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(),
            2097151
        );

        // let buf = &mut &vec![255, 255, 255, 255, 7][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), 2147483647);
        let buf = vec![255, 255, 255, 255, 7];
        assert_eq!(
            i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(),
            2147483647
        );

        // let buf = &mut &vec![255, 255, 255, 255, 15][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), -1);
        let buf = vec![255, 255, 255, 255, 15];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), -1);

        // let buf = &mut &vec![128, 128, 128, 128, 8][..];
        // assert_eq!(i32::azalea_read_var(buf).unwrap(), -2147483648);
        let buf = vec![128, 128, 128, 128, 8];
        assert_eq!(
            i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(),
            -2147483648
        );
    }

    #[test]
    fn test_read_varint_longer() {
        let buf = vec![138, 56, 0, 135, 56, 123];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), 7178);
    }

    #[test]
    fn test_write_string_limit_is_an_error() {
        // Utf8String.write: at most 32767 UTF-16 units, an error (not a
        // panic) past that
        let ok = "\u{20ac}".repeat(32767);
        let mut buf = Vec::new();
        ok.azalea_write(&mut buf).unwrap();
        assert_eq!(String::azalea_read(&mut Cursor::new(&buf[..])).unwrap(), ok);
        let too_long = "\u{20ac}".repeat(32768);
        assert!(too_long.azalea_write(&mut Vec::new()).is_err());
    }

    #[test]
    fn test_read_varint_too_big() {
        // VarInt.read/VarLong.read: a continuation bit on the last allowed
        // byte is an error, not the value so far
        let buf = vec![255, 255, 255, 255, 15];
        assert_eq!(i32::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), -1);
        let buf = vec![255, 255, 255, 255, 255, 1];
        assert!(matches!(
            i32::azalea_read_var(&mut Cursor::new(&buf)),
            Err(BufReadError::InvalidVarInt)
        ));
        let mut buf = vec![255; 9];
        buf.push(1);
        assert_eq!(i64::azalea_read_var(&mut Cursor::new(&buf)).unwrap(), -1);
        let mut buf = vec![255; 10];
        buf.push(1);
        assert!(matches!(
            i64::azalea_read_var(&mut Cursor::new(&buf)),
            Err(BufReadError::InvalidVarLong)
        ));
    }

    #[test]
    fn test_write_varlong() {
        let mut buf = Vec::new();
        0u64.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![0]);

        let mut buf = Vec::new();
        1u64.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![1]);

        let mut buf = Vec::new();
        9223372036854775807u64.azalea_write_var(&mut buf).unwrap();
        assert_eq!(buf, vec![255, 255, 255, 255, 255, 255, 255, 255, 127]);
    }

    /// A writer that counts its `write` calls.
    #[derive(Default)]
    struct CountedWrites {
        bytes: Vec<u8>,
        writes: usize,
    }
    impl std::io::Write for CountedWrites {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A VarInt or VarLong of any length is one write, with the bytes that
    /// vanilla's `VarInt.write` and `VarLong.write` give, and reads back.
    #[test]
    fn a_var_number_is_written_at_once() {
        let ints: [(i32, &[u8]); 7] = [
            (0, &[0]),
            (127, &[127]),
            (128, &[128, 1]),
            (25565, &[221, 199, 1]),
            (i32::MAX, &[255, 255, 255, 255, 7]),
            (-1, &[255, 255, 255, 255, 15]),
            (i32::MIN, &[128, 128, 128, 128, 8]),
        ];
        for (value, bytes) in ints {
            let mut out = CountedWrites::default();
            value.azalea_write_var(&mut out).unwrap();
            assert_eq!(out.bytes, bytes, "{value}");
            assert_eq!(out.writes, 1, "{value}");
            let read = i32::azalea_read_var(&mut Cursor::new(bytes)).unwrap();
            assert_eq!(read, value);
        }

        let longs: [(i64, &[u8]); 5] = [
            (0, &[0]),
            (128, &[128, 1]),
            (i64::MAX, &[255, 255, 255, 255, 255, 255, 255, 255, 127]),
            (-1, &[255, 255, 255, 255, 255, 255, 255, 255, 255, 1]),
            (i64::MIN, &[128, 128, 128, 128, 128, 128, 128, 128, 128, 1]),
        ];
        for (value, bytes) in longs {
            let mut out = CountedWrites::default();
            value.azalea_write_var(&mut out).unwrap();
            assert_eq!(out.bytes, bytes, "{value}");
            assert_eq!(out.writes, 1, "{value}");
            let read = i64::azalea_read_var(&mut Cursor::new(bytes)).unwrap();
            assert_eq!(read, value);
        }
    }

    #[test]
    fn test_list() {
        let original_vec = vec!["a".to_owned(), "bc".to_owned(), "def".to_owned()];

        let mut buf = Vec::new();
        original_vec.azalea_write(&mut buf).unwrap();

        dbg!(&buf);

        let result = Vec::<String>::azalea_read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(result, original_vec);
    }

    #[test]
    fn test_int_id_list() {
        let mut buf = Vec::new();
        vec![1, 2, 3].azalea_write_var(&mut buf).unwrap();

        let result = Vec::<i32>::azalea_read_var(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(result, vec![1, 2, 3]);
    }

    #[test]
    fn test_map() {
        let original_map = HashMap::from([
            ("a".to_owned(), 1),
            ("bc".to_owned(), 23),
            ("def".to_owned(), 456),
        ]);
        let mut buf = Vec::new();
        original_map.azalea_write_var(&mut buf).unwrap();

        let result = HashMap::<String, i32>::azalea_read_var(&mut Cursor::new(&buf)).unwrap();

        assert_eq!(result, original_map);
    }

    #[test]
    fn test_long() {
        let mut buf: Vec<u8> = Vec::new();
        123456u64.azalea_write(&mut buf).unwrap();

        assert_eq!(u64::azalea_read(&mut Cursor::new(&buf)).unwrap(), 123456);
    }
}
