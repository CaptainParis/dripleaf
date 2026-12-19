//! `#[derive(AzBuf)]` on enums: variant ids and tuple variants.

use std::io::Cursor;

use azalea_buf::AzBuf;

fn written(value: &impl AzBuf) -> Vec<u8> {
    let mut buf = Vec::new();
    value.azalea_write(&mut buf).unwrap();
    buf
}

fn read<T: AzBuf>(bytes: &[u8]) -> T {
    let mut cursor = Cursor::new(bytes);
    let value = T::azalea_read(&mut cursor).unwrap();
    assert_eq!(cursor.position() as usize, bytes.len());
    value
}

/// An implicit discriminant after an explicit one continues from it. The
/// writer used to give `Second` the id of `First` (while the reader had it
/// right), so the two variants were written identically.
#[derive(AzBuf, Clone, Debug, PartialEq)]
#[repr(u32)]
enum ExplicitThenImplicit {
    First(u8) = 5,
    Second(u8),
    Third { value: u8 },
    Jump = 20,
    AfterJump(u8),
}

#[test]
fn implicit_discriminants_continue_from_an_explicit_one() {
    let cases = [
        (ExplicitThenImplicit::First(1), vec![5, 1]),
        (ExplicitThenImplicit::Second(2), vec![6, 2]),
        (ExplicitThenImplicit::Third { value: 3 }, vec![7, 3]),
        (ExplicitThenImplicit::Jump, vec![20]),
        (ExplicitThenImplicit::AfterJump(4), vec![21, 4]),
    ];
    for (value, bytes) in cases {
        assert_eq!(written(&value), bytes, "{value:?}");
        assert_eq!(read::<ExplicitThenImplicit>(&bytes), value);
    }
}

/// The same with no explicit discriminant on the first variant.
#[derive(AzBuf, Clone, Debug, PartialEq)]
#[repr(u32)]
enum ImplicitThenExplicit {
    Zero(u8),
    One(u8),
    Ten(u8) = 10,
    Eleven(u8),
}

#[test]
fn implicit_discriminants_start_at_zero() {
    let cases = [
        (ImplicitThenExplicit::Zero(9), vec![0, 9]),
        (ImplicitThenExplicit::One(9), vec![1, 9]),
        (ImplicitThenExplicit::Ten(9), vec![10, 9]),
        (ImplicitThenExplicit::Eleven(9), vec![11, 9]),
    ];
    for (value, bytes) in cases {
        assert_eq!(written(&value), bytes, "{value:?}");
        assert_eq!(read::<ImplicitThenExplicit>(&bytes), value);
    }
}

/// A tuple variant with more than one field. The reader used to expand to
/// `Self::Pair(a), Self::Pair(b),`, which didn't compile.
#[derive(AzBuf, Clone, Debug, PartialEq)]
enum TupleVariants {
    Unit,
    Single(u8),
    Pair(u8, #[var] i32),
    Triple(#[limit(4)] String, u16, Option<u8>),
    /// One field that is itself a tuple.
    Nested((u8, u8)),
}

#[test]
fn multi_field_tuple_variants_round_trip() {
    let cases = [
        (TupleVariants::Unit, vec![0]),
        (TupleVariants::Single(7), vec![1, 7]),
        (TupleVariants::Pair(7, 300), vec![2, 7, 0xac, 0x02]),
        (
            TupleVariants::Triple("ab".to_owned(), 0x0102, Some(3)),
            vec![3, 2, b'a', b'b', 1, 2, 1, 3],
        ),
        (TupleVariants::Nested((8, 9)), vec![4, 8, 9]),
    ];
    for (value, bytes) in cases {
        assert_eq!(written(&value), bytes, "{value:?}");
        assert_eq!(read::<TupleVariants>(&bytes), value);
    }

    // the limit on a tuple variant's field is applied
    let too_long = [3, 5, b'a', b'b', b'c', b'd', b'e', 0, 0, 0];
    assert!(TupleVariants::azalea_read(&mut Cursor::new(&too_long[..])).is_err());
}
