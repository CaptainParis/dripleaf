use super::{NbtTag, compound::NbtCompound};
use crate::{
    common::{
        BYTE_ARRAY_ID, BYTE_ID, COMPOUND_ID, DOUBLE_ID, END_ID, FLOAT_ID, INT_ARRAY_ID, INT_ID,
        LIST_ID, LONG_ARRAY_ID, LONG_ID, SHORT_ID, STRING_ID, slice_i8_into_u8,
        slice_into_u8_big_endian, write_string, write_u32, write_with_u32_length,
    },
    fastvec::{FastVec, FastVecFromVec},
    mutf8::Mutf8String,
};

/// A list of NBT tags of a single type.
#[repr(u8)]
#[derive(Debug, Default, Clone, PartialEq)]
pub enum NbtList {
    #[default]
    Empty = END_ID,
    Byte(Vec<i8>) = BYTE_ID,
    Short(Vec<i16>) = SHORT_ID,
    Int(Vec<i32>) = INT_ID,
    Long(Vec<i64>) = LONG_ID,
    Float(Vec<f32>) = FLOAT_ID,
    Double(Vec<f64>) = DOUBLE_ID,
    ByteArray(Vec<Vec<u8>>) = BYTE_ARRAY_ID,
    String(Vec<Mutf8String>) = STRING_ID,
    List(Vec<NbtList>) = LIST_ID,
    Compound(Vec<NbtCompound>) = COMPOUND_ID,
    IntArray(Vec<Vec<i32>>) = INT_ARRAY_ID,
    LongArray(Vec<Vec<i64>>) = LONG_ARRAY_ID,
}
impl NbtList {
    pub fn write(&self, data: &mut Vec<u8>) {
        self.write_fastvec(&mut FastVecFromVec::new(data));
    }

    pub(crate) fn write_fastvec(&self, data: &mut FastVec<u8>) {
        // fast path for compound since it's very common to have lists of compounds
        if let NbtList::Compound(compounds) = self {
            data.reserve(5);
            // SAFETY: we just reserved 5 bytes
            unsafe {
                data.push_unchecked(COMPOUND_ID);
                data.extend_from_slice_unchecked(&(compounds.len() as u32).to_be_bytes());
            }
            for compound in compounds {
                compound.write_fastvec(data);
            }
            return;
        }

        data.push(self.id());
        match self {
            NbtList::Empty => {
                data.extend_from_slice(&0u32.to_be_bytes());
            }
            NbtList::Byte(bytes) => {
                write_with_u32_length(data, 1, slice_i8_into_u8(bytes));
            }
            NbtList::Short(shorts) => {
                write_with_u32_length(data, 2, &slice_into_u8_big_endian(shorts));
            }
            NbtList::Int(ints) => {
                write_with_u32_length(data, 4, &slice_into_u8_big_endian(ints));
            }
            NbtList::Long(longs) => {
                write_with_u32_length(data, 8, &slice_into_u8_big_endian(longs));
            }
            NbtList::Float(floats) => {
                write_with_u32_length(data, 4, &slice_into_u8_big_endian(floats));
            }
            NbtList::Double(doubles) => {
                write_with_u32_length(data, 8, &slice_into_u8_big_endian(doubles));
            }
            NbtList::ByteArray(byte_arrays) => {
                write_u32(data, byte_arrays.len() as u32);
                for array in byte_arrays {
                    write_with_u32_length(data, 1, array);
                }
            }
            NbtList::String(strings) => {
                write_u32(data, strings.len() as u32);
                for string in strings {
                    write_string(data, string);
                }
            }
            NbtList::List(lists) => {
                write_u32(data, lists.len() as u32);
                for list in lists {
                    list.write_fastvec(data);
                }
            }
            NbtList::Compound(_) => {
                // network-safe: a Compound list returned in the fast path above
                unreachable!("fast path for compound should have been taken")
            }
            NbtList::IntArray(int_arrays) => {
                write_u32(data, int_arrays.len() as u32);
                for array in int_arrays {
                    write_with_u32_length(data, 4, &slice_into_u8_big_endian(array));
                }
            }
            NbtList::LongArray(long_arrays) => {
                write_u32(data, long_arrays.len() as u32);
                for array in long_arrays {
                    write_with_u32_length(data, 8, &slice_into_u8_big_endian(array));
                }
            }
        }
    }

    /// Get the numerical ID of the tag type.
    #[inline]
    pub fn id(&self) -> u8 {
        // SAFETY: Because `Self` is marked `repr(u8)`, its layout is a `repr(C)`
        // `union` between `repr(C)` structs, each of which has the `u8`
        // discriminant as its first field, so we can read the discriminant
        // without offsetting the pointer.
        unsafe { *<*const _>::from(self).cast::<u8>() }
    }

    pub fn bytes(&self) -> Option<&[i8]> {
        match self {
            NbtList::Byte(bytes) => Some(bytes),
            _ => None,
        }
    }
    pub fn into_bytes(self) -> Option<Vec<i8>> {
        match self {
            NbtList::Byte(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn shorts(&self) -> Option<Vec<i16>> {
        match self {
            NbtList::Short(shorts) => Some(shorts.to_vec()),
            _ => None,
        }
    }
    pub fn into_shorts(self) -> Option<Vec<i16>> {
        match self {
            NbtList::Short(shorts) => Some(shorts),
            _ => None,
        }
    }

    pub fn ints(&self) -> Option<Vec<i32>> {
        match self {
            NbtList::Int(ints) => Some(ints.to_vec()),
            _ => None,
        }
    }
    pub fn into_ints(self) -> Option<Vec<i32>> {
        match self {
            NbtList::Int(ints) => Some(ints),
            _ => None,
        }
    }

    pub fn longs(&self) -> Option<Vec<i64>> {
        match self {
            NbtList::Long(longs) => Some(longs.to_vec()),
            _ => None,
        }
    }
    pub fn into_longs(self) -> Option<Vec<i64>> {
        match self {
            NbtList::Long(longs) => Some(longs),
            _ => None,
        }
    }

    pub fn floats(&self) -> Option<Vec<f32>> {
        match self {
            NbtList::Float(floats) => Some(floats.to_vec()),
            _ => None,
        }
    }
    pub fn into_floats(self) -> Option<Vec<f32>> {
        match self {
            NbtList::Float(floats) => Some(floats),
            _ => None,
        }
    }

    pub fn doubles(&self) -> Option<Vec<f64>> {
        match self {
            NbtList::Double(doubles) => Some(doubles.to_vec()),
            _ => None,
        }
    }
    pub fn into_doubles(self) -> Option<Vec<f64>> {
        match self {
            NbtList::Double(doubles) => Some(doubles),
            _ => None,
        }
    }

    pub fn byte_arrays(&self) -> Option<&[Vec<u8>]> {
        match self {
            NbtList::ByteArray(byte_arrays) => Some(byte_arrays),
            _ => None,
        }
    }
    pub fn into_byte_arrays(self) -> Option<Vec<Vec<u8>>> {
        match self {
            NbtList::ByteArray(byte_arrays) => Some(byte_arrays),
            _ => None,
        }
    }

    pub fn strings(&self) -> Option<&[Mutf8String]> {
        match self {
            NbtList::String(strings) => Some(strings),
            _ => None,
        }
    }
    pub fn into_strings(self) -> Option<Vec<Mutf8String>> {
        match self {
            NbtList::String(strings) => Some(strings),
            _ => None,
        }
    }

    pub fn lists(&self) -> Option<&[NbtList]> {
        match self {
            NbtList::List(lists) => Some(lists),
            _ => None,
        }
    }
    pub fn into_lists(self) -> Option<Vec<NbtList>> {
        match self {
            NbtList::List(lists) => Some(lists),
            _ => None,
        }
    }

    pub fn compounds(&self) -> Option<&[NbtCompound]> {
        match self {
            NbtList::Compound(compounds) => Some(compounds),
            _ => None,
        }
    }
    pub fn into_compounds(self) -> Option<Vec<NbtCompound>> {
        match self {
            NbtList::Compound(compounds) => Some(compounds),
            _ => None,
        }
    }

    pub fn int_arrays(&self) -> Option<&[Vec<i32>]> {
        match self {
            NbtList::IntArray(int_arrays) => Some(int_arrays),
            _ => None,
        }
    }
    pub fn into_int_arrays(self) -> Option<Vec<Vec<i32>>> {
        match self {
            NbtList::IntArray(int_arrays) => Some(int_arrays),
            _ => None,
        }
    }

    pub fn long_arrays(&self) -> Option<&[Vec<i64>]> {
        match self {
            NbtList::LongArray(long_arrays) => Some(long_arrays),
            _ => None,
        }
    }
    pub fn into_long_arrays(self) -> Option<Vec<Vec<i64>>> {
        match self {
            NbtList::LongArray(long_arrays) => Some(long_arrays),
            _ => None,
        }
    }

    pub fn as_nbt_tags(&self) -> Vec<super::NbtTag> {
        match self {
            NbtList::Empty => vec![],
            NbtList::Byte(bytes) => bytes.iter().copied().map(super::NbtTag::Byte).collect(),
            NbtList::Short(shorts) => shorts.iter().copied().map(super::NbtTag::Short).collect(),
            NbtList::Int(ints) => ints.iter().copied().map(super::NbtTag::Int).collect(),
            NbtList::Long(longs) => longs.iter().copied().map(super::NbtTag::Long).collect(),
            NbtList::Float(floats) => floats.iter().copied().map(super::NbtTag::Float).collect(),
            NbtList::Double(doubles) => {
                doubles.iter().copied().map(super::NbtTag::Double).collect()
            }
            NbtList::ByteArray(byte_arrays) => byte_arrays
                .iter()
                .cloned()
                .map(super::NbtTag::ByteArray)
                .collect(),
            NbtList::String(strings) => {
                strings.iter().cloned().map(super::NbtTag::String).collect()
            }
            NbtList::List(lists) => lists.iter().cloned().map(super::NbtTag::List).collect(),
            NbtList::Compound(compounds) => compounds
                .iter()
                .cloned()
                .map(super::NbtTag::Compound)
                .collect(),
            NbtList::IntArray(int_arrays) => int_arrays
                .iter()
                .cloned()
                .map(super::NbtTag::IntArray)
                .collect(),
            NbtList::LongArray(long_arrays) => long_arrays
                .iter()
                .cloned()
                .map(super::NbtTag::LongArray)
                .collect(),
        }
    }
}

impl From<Vec<i8>> for NbtList {
    fn from(bytes: Vec<i8>) -> Self {
        NbtList::Byte(bytes)
    }
}
impl From<Vec<i16>> for NbtList {
    fn from(shorts: Vec<i16>) -> Self {
        NbtList::Short(shorts)
    }
}
impl From<Vec<i32>> for NbtList {
    fn from(ints: Vec<i32>) -> Self {
        NbtList::Int(ints)
    }
}
impl From<Vec<i64>> for NbtList {
    fn from(longs: Vec<i64>) -> Self {
        NbtList::Long(longs)
    }
}
impl From<Vec<f32>> for NbtList {
    fn from(floats: Vec<f32>) -> Self {
        NbtList::Float(floats)
    }
}
impl From<Vec<f64>> for NbtList {
    fn from(doubles: Vec<f64>) -> Self {
        NbtList::Double(doubles)
    }
}
impl From<Vec<Vec<u8>>> for NbtList {
    fn from(byte_arrays: Vec<Vec<u8>>) -> Self {
        NbtList::ByteArray(byte_arrays)
    }
}
impl From<Vec<Mutf8String>> for NbtList {
    fn from(strings: Vec<Mutf8String>) -> Self {
        NbtList::String(strings)
    }
}
impl From<Vec<String>> for NbtList {
    fn from(strings: Vec<String>) -> Self {
        NbtList::String(strings.into_iter().map(Mutf8String::from).collect())
    }
}
impl From<Vec<NbtList>> for NbtList {
    fn from(lists: Vec<NbtList>) -> Self {
        NbtList::List(lists)
    }
}
impl From<Vec<NbtCompound>> for NbtList {
    fn from(compounds: Vec<NbtCompound>) -> Self {
        NbtList::Compound(compounds)
    }
}
impl From<Vec<Vec<i32>>> for NbtList {
    fn from(int_arrays: Vec<Vec<i32>>) -> Self {
        NbtList::IntArray(int_arrays)
    }
}
impl From<Vec<Vec<i64>>> for NbtList {
    fn from(long_arrays: Vec<Vec<i64>>) -> Self {
        NbtList::LongArray(long_arrays)
    }
}

impl From<Vec<NbtTag>> for NbtList {
    /// Convert a Vec of `NbtTag` into an `NbtList`.
    ///
    /// Items of heterogeneous lists are wrapped in NBT compounds.
    fn from(tags: Vec<NbtTag>) -> Self {
        /// Make the list of the variant that the first tag is, out of tags
        /// that are all of that variant.
        macro_rules! homogeneous_list {
            ($tags:expr, $( $variant:ident => $into_fn:ident),+ $(,)?) => {
                match $tags.first() {
                    $(
                    // every tag is this variant, so filter_map keeps them all
                    Some(NbtTag::$variant(_)) => NbtList::from(
                        $tags
                            .into_iter()
                            .filter_map(NbtTag::$into_fn)
                            .collect::<Vec<_>>(),
                    ),
                    )+
                    // no tags make an empty list of compounds, as wrapping them would
                    None => NbtList::from(Vec::<NbtCompound>::new()),
                }
            }
        }

        // The types are compared through a reference, so that the tags don't have to be cloned
        // to find out whether they can be moved into a list of their type.
        let first_id = tags.first().map(NbtTag::id);
        let is_homogeneous = tags.iter().all(|tag| Some(tag.id()) == first_id);

        if is_homogeneous {
            homogeneous_list!(
                tags,
                Byte => into_byte,
                Short => into_short,
                Int => into_int,
                Long => into_long,
                Float => into_float,
                Double => into_double,
                ByteArray => into_byte_array,
                String => into_string,
                List => into_list,
                Compound => into_compound,
                IntArray => into_int_array,
                LongArray => into_long_array
            )
        } else {
            NbtList::from(
                tags.into_iter()
                    .map(Into::into)
                    .collect::<Vec<NbtCompound>>(),
            )
        }
    }
}
impl<const N: usize, T: Into<NbtTag>> From<[T; N]> for NbtList {
    fn from(tags: [T; N]) -> Self {
        NbtList::from(tags.into_iter().map(Into::into).collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToNbtTag;

    #[test]
    fn test_nbt_list_from_homogeneous_tags() {
        let tags: Vec<NbtTag> = (0..5).map(|x| x.to_nbt_tag()).collect();

        let list: NbtList = tags.into();

        assert_eq!(list, NbtList::Int((0..5).collect()))
    }

    #[test]
    fn test_nbt_list_from_heterogeneous_tags() {
        let tags = vec![1i8.to_nbt_tag(), 1i16.to_nbt_tag()];

        let list: NbtList = tags.into();

        assert_eq!(
            list,
            NbtList::Compound(vec![1i8.to_nbt_tag().into(), 1i16.to_nbt_tag().into()])
        );
    }

    #[test]
    fn list_from_tags_of_each_type() {
        let compound = NbtCompound::from_values(vec![("k".into(), NbtTag::Int(1))]);
        // a compound that `NbtCompound::from(NbtTag)` would wrap in another one
        let wrappable = NbtCompound::from_values(vec![("".into(), NbtTag::Int(2))]);

        let cases: Vec<(Vec<NbtTag>, NbtList)> = vec![
            (
                vec![NbtTag::Byte(1), NbtTag::Byte(-2)],
                NbtList::Byte(vec![1, -2]),
            ),
            (
                vec![NbtTag::Short(1), NbtTag::Short(-2)],
                NbtList::Short(vec![1, -2]),
            ),
            (vec![NbtTag::Int(7)], NbtList::Int(vec![7])),
            (
                vec![NbtTag::Long(1), NbtTag::Long(i64::MIN)],
                NbtList::Long(vec![1, i64::MIN]),
            ),
            (
                vec![NbtTag::Float(1.5), NbtTag::Float(-0.0)],
                NbtList::Float(vec![1.5, -0.0]),
            ),
            (
                vec![NbtTag::Double(1.5), NbtTag::Double(2.5)],
                NbtList::Double(vec![1.5, 2.5]),
            ),
            (
                vec![NbtTag::ByteArray(vec![1, 2]), NbtTag::ByteArray(vec![])],
                NbtList::ByteArray(vec![vec![1, 2], vec![]]),
            ),
            (
                vec![NbtTag::String("a".into()), NbtTag::String("".into())],
                NbtList::String(vec!["a".into(), "".into()]),
            ),
            (
                vec![
                    NbtTag::List(NbtList::Int(vec![1])),
                    NbtTag::List(NbtList::Empty),
                    NbtTag::List(NbtList::String(vec!["s".into()])),
                ],
                NbtList::List(vec![
                    NbtList::Int(vec![1]),
                    NbtList::Empty,
                    NbtList::String(vec!["s".into()]),
                ]),
            ),
            // compounds are moved as they are, also the one that would be wrapped
            (
                vec![
                    NbtTag::Compound(compound.clone()),
                    NbtTag::Compound(wrappable.clone()),
                    NbtTag::Compound(NbtCompound::new()),
                ],
                NbtList::Compound(vec![
                    compound.clone(),
                    wrappable.clone(),
                    NbtCompound::new(),
                ]),
            ),
            (
                vec![NbtTag::IntArray(vec![1, 2]), NbtTag::IntArray(vec![])],
                NbtList::IntArray(vec![vec![1, 2], vec![]]),
            ),
            (
                vec![NbtTag::LongArray(vec![1, 2]), NbtTag::LongArray(vec![])],
                NbtList::LongArray(vec![vec![1, 2], vec![]]),
            ),
            // no tags
            (vec![], NbtList::Compound(vec![])),
        ];
        for (tags, expected) in cases {
            assert_eq!(NbtList::from(tags.clone()), expected, "{tags:?}");
        }
    }

    #[test]
    fn list_from_tags_of_mixed_types() {
        let wrapped = |tag: NbtTag| NbtCompound::from_values(vec![("".into(), tag)]);
        let compound = NbtCompound::from_values(vec![("k".into(), NbtTag::Int(1))]);
        let wrappable = NbtCompound::from_values(vec![("".into(), NbtTag::Int(2))]);

        // the tag of another type is the last one, the first one, and in the middle
        let ints_then_string = vec![NbtTag::Int(1), NbtTag::Int(2), NbtTag::String("s".into())];
        assert_eq!(
            NbtList::from(ints_then_string),
            NbtList::Compound(vec![
                wrapped(NbtTag::Int(1)),
                wrapped(NbtTag::Int(2)),
                wrapped(NbtTag::String("s".into())),
            ])
        );
        let string_then_ints = vec![NbtTag::String("s".into()), NbtTag::Int(1), NbtTag::Int(2)];
        assert_eq!(
            NbtList::from(string_then_ints),
            NbtList::Compound(vec![
                wrapped(NbtTag::String("s".into())),
                wrapped(NbtTag::Int(1)),
                wrapped(NbtTag::Int(2)),
            ])
        );
        // types of the same size that aren't the same type
        assert_eq!(
            NbtList::from(vec![NbtTag::Int(1), NbtTag::Float(1.0), NbtTag::Int(3)]),
            NbtList::Compound(vec![
                wrapped(NbtTag::Int(1)),
                wrapped(NbtTag::Float(1.0)),
                wrapped(NbtTag::Int(3)),
            ])
        );

        // among other types, a compound stays as it is unless its only key is ""
        let mixed = vec![
            NbtTag::Compound(compound.clone()),
            NbtTag::Compound(wrappable.clone()),
            NbtTag::Byte(3),
        ];
        assert_eq!(
            NbtList::from(mixed),
            NbtList::Compound(vec![
                compound,
                wrapped(NbtTag::Compound(wrappable)),
                wrapped(NbtTag::Byte(3)),
            ])
        );
    }

    /// The tags are moved into the list: what they own isn't copied.
    #[test]
    fn list_from_tags_moves_the_tags() {
        let strings = vec![
            NbtTag::String("first string".into()),
            NbtTag::String("second string".into()),
        ];
        let addresses = |strings: &[&crate::Mutf8Str]| {
            strings
                .iter()
                .map(|s| s.as_bytes().as_ptr())
                .collect::<Vec<_>>()
        };
        let before = addresses(
            &strings
                .iter()
                .filter_map(NbtTag::string)
                .collect::<Vec<_>>(),
        );
        let NbtList::String(list) = NbtList::from(strings) else {
            panic!("expected a list of strings");
        };
        let after = addresses(&list.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        assert_eq!(before, after);
    }
}
