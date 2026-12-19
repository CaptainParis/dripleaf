//! The owned variant of NBT. This is useful if you're writing NBT or if you
//! can't keep a reference to the original data.

mod compound;
mod list;
mod read;
#[cfg(feature = "serde")]
mod serde_impl;

use std::{io::Cursor, ops::Deref};

pub use self::{compound::NbtCompound, list::NbtList};
use crate::{
    Error, Mutf8Str,
    common::{
        BYTE_ARRAY_ID, BYTE_ID, COMPOUND_ID, DOUBLE_ID, END_ID, FLOAT_ID, INT_ARRAY_ID, INT_ID,
        LIST_ID, LONG_ARRAY_ID, LONG_ID, SHORT_ID, STRING_ID, read_string,
        slice_into_u8_big_endian, write_string,
    },
    error::NonRootError,
    fastvec::{FastVec, FastVecFromVec},
    mutf8::Mutf8String,
    reader::{Reader, ReaderFromCursor},
};

/// Read a normal root NBT compound. This is either empty or has a name and
/// compound tag.
///
/// Returns `Ok(Nbt::None)` if there is no data.
pub fn read(data: &mut Cursor<&[u8]>) -> Result<Nbt, Error> {
    let mut reader = ReaderFromCursor::new(data);
    Nbt::read(&mut reader)
}
/// Read a root NBT compound, but without reading the name. This is used in
/// Minecraft when reading NBT over the network.
///
/// This is similar to [`read_tag`], but returns an [`Nbt`] instead
/// (guaranteeing it'll be either empty or a compound).
pub fn read_unnamed(data: &mut Cursor<&[u8]>) -> Result<Nbt, Error> {
    let mut reader = ReaderFromCursor::new(data);
    Nbt::read_unnamed(&mut reader)
}
/// Read a compound tag. This may have any number of items.
pub fn read_compound(data: &mut Cursor<&[u8]>) -> Result<NbtCompound, NonRootError> {
    let mut reader = ReaderFromCursor::new(data);
    NbtCompound::read(&mut reader)
}
/// Read an NBT tag, without reading its name. This may be any type of tag
/// except for an end tag. If you need to be able to handle end tags, use
/// [`read_optional_tag`].
pub fn read_tag(data: &mut Cursor<&[u8]>) -> Result<NbtTag, NonRootError> {
    let mut reader = ReaderFromCursor::new(data);
    NbtTag::read(&mut reader)
}
/// Read any NBT tag, without reading its name. This may be any type of tag,
/// including an end tag.
///
/// Returns `Ok(None)` if there is no data.
pub fn read_optional_tag(data: &mut Cursor<&[u8]>) -> Result<Option<NbtTag>, NonRootError> {
    let mut reader = ReaderFromCursor::new(data);
    NbtTag::read_optional(&mut reader)
}

/// A complete NBT container. This contains a name and a compound tag.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BaseNbt {
    name: Mutf8String,
    tag: NbtCompound,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Nbt {
    Some(BaseNbt),
    #[default]
    None,
}

impl Nbt {
    pub fn new(name: Mutf8String, tag: NbtCompound) -> Self {
        Self::Some(BaseNbt { name, tag })
    }

    /// Reads NBT from the given data. Returns `Ok(Nbt::None)` if there is no
    /// data.
    fn read(data: &mut Reader<'_>) -> Result<Nbt, Error> {
        let root_type = data.read_u8().map_err(|_| Error::UnexpectedEof)?;
        if root_type == END_ID {
            return Ok(Nbt::None);
        }
        if root_type != COMPOUND_ID {
            return Err(Error::InvalidRootType(root_type));
        }
        let name = read_string(data)?.to_owned();
        let tag = NbtCompound::read(data)?;

        Ok(Nbt::Some(BaseNbt { name, tag }))
    }

    fn read_unnamed(data: &mut Reader<'_>) -> Result<Nbt, Error> {
        let root_type = data.read_u8().map_err(|_| Error::UnexpectedEof)?;
        if root_type == END_ID {
            return Ok(Nbt::None);
        }
        if root_type != COMPOUND_ID {
            return Err(Error::InvalidRootType(root_type));
        }
        let tag = NbtCompound::read(data)?;

        Ok(Nbt::Some(BaseNbt {
            name: Mutf8String::from(""),
            tag,
        }))
    }

    pub fn write(&self, data: &mut Vec<u8>) {
        match self {
            Nbt::Some(nbt) => nbt.write(data),
            Nbt::None => {
                data.push(END_ID);
            }
        }
    }

    pub fn write_unnamed(&self, data: &mut Vec<u8>) {
        match self {
            Nbt::Some(nbt) => nbt.write_unnamed(data),
            Nbt::None => {
                data.push(END_ID);
            }
        }
    }

    pub fn unwrap(self) -> BaseNbt {
        match self {
            Nbt::Some(nbt) => nbt,
            // network-safe: like Option::unwrap, the caller asks for the panic. Each call is an
            // `.unwrap()` in the calling crate and is justified there.
            Nbt::None => panic!("called `OptionalNbt::unwrap()` on a `None` value"),
        }
    }

    pub fn unwrap_or<'a>(&'a self, default: &'a BaseNbt) -> &'a BaseNbt {
        match self {
            Nbt::Some(nbt) => nbt,
            Nbt::None => default,
        }
    }

    pub fn is_some(&self) -> bool {
        match self {
            Nbt::Some(_) => true,
            Nbt::None => false,
        }
    }

    pub fn is_none(&self) -> bool {
        !self.is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Mutf8Str, &NbtTag)> {
        const EMPTY: &NbtCompound = &NbtCompound { values: Vec::new() };

        if let Nbt::Some(nbt) = self {
            nbt.iter()
        } else {
            EMPTY.iter()
        }
    }
}
impl Deref for Nbt {
    type Target = BaseNbt;

    fn deref(&self) -> &Self::Target {
        const EMPTY: &BaseNbt = &BaseNbt {
            name: Mutf8String { vec: Vec::new() },
            tag: NbtCompound { values: Vec::new() },
        };

        match self {
            Nbt::Some(nbt) => nbt,
            Nbt::None => EMPTY,
        }
    }
}

impl IntoIterator for Nbt {
    type Item = (Mutf8String, NbtTag);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        const EMPTY: NbtCompound = NbtCompound { values: Vec::new() };

        match self {
            Nbt::Some(nbt) => nbt.tag.into_iter(),
            Nbt::None => EMPTY.into_iter(),
        }
    }
}

impl BaseNbt {
    pub fn new(name: impl Into<Mutf8String>, tag: NbtCompound) -> Self {
        let name = name.into();
        Self { name, tag }
    }

    /// Get the name of the NBT compound. This is often an empty string.
    pub fn name(&self) -> &Mutf8Str {
        &self.name
    }

    /// Writes the NBT to the given buffer.
    pub fn write(&self, data: &mut Vec<u8>) {
        self.write_fastvec(&mut FastVecFromVec::new(data));
    }

    /// Writes the NBT to the given buffer.
    fn write_fastvec(&self, data: &mut FastVec<u8>) {
        data.push(COMPOUND_ID);
        write_string(data, &self.name);
        self.tag.write_fastvec(data);
    }

    pub fn write_unnamed(&self, data: &mut Vec<u8>) {
        data.push(COMPOUND_ID);
        self.tag.write(data);
    }

    pub fn as_compound(self) -> NbtCompound {
        self.tag
    }
}

impl IntoIterator for BaseNbt {
    type Item = (Mutf8String, NbtTag);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.tag.into_iter()
    }
}

impl Deref for BaseNbt {
    type Target = NbtCompound;

    fn deref(&self) -> &Self::Target {
        &self.tag
    }
}

/// A single NBT tag.
#[repr(u8)]
#[derive(Debug, Clone, PartialEq)]
pub enum NbtTag {
    Byte(i8) = BYTE_ID,
    Short(i16) = SHORT_ID,
    Int(i32) = INT_ID,
    Long(i64) = LONG_ID,
    Float(f32) = FLOAT_ID,
    Double(f64) = DOUBLE_ID,
    ByteArray(Vec<u8>) = BYTE_ARRAY_ID,
    String(Mutf8String) = STRING_ID,
    List(NbtList) = LIST_ID,
    Compound(NbtCompound) = COMPOUND_ID,
    IntArray(Vec<i32>) = INT_ARRAY_ID,
    LongArray(Vec<i64>) = LONG_ARRAY_ID,
}
impl NbtTag {
    /// Get the numerical ID of the tag type.
    #[inline]
    pub fn id(&self) -> u8 {
        // SAFETY: Because `Self` is marked `repr(u8)`, its layout is a `repr(C)`
        // `union` between `repr(C)` structs, each of which has the `u8`
        // discriminant as its first field, so we can read the discriminant
        // without offsetting the pointer.
        unsafe { *<*const _>::from(self).cast::<u8>() }
    }

    fn read(data: &mut Reader<'_>) -> Result<Self, NonRootError> {
        let tag_type = data.read_u8()?;
        read::read_tag(data, tag_type)
    }

    fn read_optional(data: &mut Reader<'_>) -> Result<Option<Self>, NonRootError> {
        let tag_type = data.read_u8()?;
        if tag_type == END_ID {
            return Ok(None);
        }
        Ok(Some(read::read_tag(data, tag_type)?))
    }

    /// Write to the data without checking that there's enough space in it.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it doesn't check that there's enough
    /// space in the data. 4 bytes MUST be reserved before calling this
    /// function.
    #[inline]
    unsafe fn write_without_tag_type_unchecked(&self, data: &mut FastVec<u8>) {
        match self {
            NbtTag::Byte(byte) => unsafe {
                data.push_unchecked(*byte as u8);
            },
            NbtTag::Short(short) => unsafe {
                data.extend_from_slice_unchecked(&short.to_be_bytes());
            },
            NbtTag::Int(int) => unsafe {
                data.extend_from_slice_unchecked(&int.to_be_bytes());
            },
            NbtTag::Long(long) => {
                data.extend_from_slice(&long.to_be_bytes());
            }
            NbtTag::Float(float) => unsafe {
                data.extend_from_slice_unchecked(&float.to_be_bytes());
            },
            NbtTag::Double(double) => {
                data.extend_from_slice(&double.to_be_bytes());
            }
            NbtTag::ByteArray(byte_array) => {
                unsafe {
                    data.extend_from_slice_unchecked(&(byte_array.len() as u32).to_be_bytes());
                }
                data.extend_from_slice(byte_array);
            }
            NbtTag::String(string) => {
                write_string(data, string);
            }
            NbtTag::List(list) => {
                list.write_fastvec(data);
            }
            NbtTag::Compound(compound) => {
                compound.write_fastvec(data);
            }
            NbtTag::IntArray(int_array) => {
                unsafe {
                    data.extend_from_slice_unchecked(&(int_array.len() as u32).to_be_bytes());
                }
                data.extend_from_slice(&slice_into_u8_big_endian(int_array));
            }
            NbtTag::LongArray(long_array) => {
                unsafe {
                    data.extend_from_slice_unchecked(&(long_array.len() as u32).to_be_bytes());
                }
                data.extend_from_slice(&slice_into_u8_big_endian(long_array));
            }
        }
    }

    pub fn write(&self, data: &mut Vec<u8>) {
        self.write_fastvec(&mut FastVecFromVec::new(data));
    }

    fn write_fastvec(&self, data: &mut FastVec<u8>) {
        data.reserve(1 + 4);
        // SAFETY: We just reserved enough space for the tag ID and 4 bytes of tag data.
        unsafe {
            data.push_unchecked(self.id());
            self.write_without_tag_type_unchecked(data);
        }
    }

    pub fn byte(&self) -> Option<i8> {
        match self {
            NbtTag::Byte(byte) => Some(*byte),
            _ => None,
        }
    }
    pub fn byte_mut(&mut self) -> Option<&mut i8> {
        match self {
            NbtTag::Byte(byte) => Some(byte),
            _ => None,
        }
    }
    pub fn into_byte(self) -> Option<i8> {
        match self {
            NbtTag::Byte(byte) => Some(byte),
            _ => None,
        }
    }

    pub fn short(&self) -> Option<i16> {
        match self {
            NbtTag::Short(short) => Some(*short),
            _ => None,
        }
    }
    pub fn short_mut(&mut self) -> Option<&mut i16> {
        match self {
            NbtTag::Short(short) => Some(short),
            _ => None,
        }
    }
    pub fn into_short(self) -> Option<i16> {
        match self {
            NbtTag::Short(short) => Some(short),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i32> {
        match self {
            NbtTag::Int(int) => Some(*int),
            _ => None,
        }
    }
    pub fn int_mut(&mut self) -> Option<&mut i32> {
        match self {
            NbtTag::Int(int) => Some(int),
            _ => None,
        }
    }
    pub fn into_int(self) -> Option<i32> {
        match self {
            NbtTag::Int(int) => Some(int),
            _ => None,
        }
    }

    pub fn long(&self) -> Option<i64> {
        match self {
            NbtTag::Long(long) => Some(*long),
            _ => None,
        }
    }
    pub fn long_mut(&mut self) -> Option<&mut i64> {
        match self {
            NbtTag::Long(long) => Some(long),
            _ => None,
        }
    }
    pub fn into_long(self) -> Option<i64> {
        match self {
            NbtTag::Long(long) => Some(long),
            _ => None,
        }
    }

    pub fn float(&self) -> Option<f32> {
        match self {
            NbtTag::Float(float) => Some(*float),
            _ => None,
        }
    }
    pub fn float_mut(&mut self) -> Option<&mut f32> {
        match self {
            NbtTag::Float(float) => Some(float),
            _ => None,
        }
    }
    pub fn into_float(self) -> Option<f32> {
        match self {
            NbtTag::Float(float) => Some(float),
            _ => None,
        }
    }

    pub fn double(&self) -> Option<f64> {
        match self {
            NbtTag::Double(double) => Some(*double),
            _ => None,
        }
    }
    pub fn double_mut(&mut self) -> Option<&mut f64> {
        match self {
            NbtTag::Double(double) => Some(double),
            _ => None,
        }
    }
    pub fn into_double(self) -> Option<f64> {
        match self {
            NbtTag::Double(double) => Some(double),
            _ => None,
        }
    }

    pub fn byte_array(&self) -> Option<&[u8]> {
        match self {
            NbtTag::ByteArray(byte_array) => Some(byte_array),
            _ => None,
        }
    }
    pub fn byte_array_mut(&mut self) -> Option<&mut Vec<u8>> {
        match self {
            NbtTag::ByteArray(byte_array) => Some(byte_array),
            _ => None,
        }
    }
    pub fn into_byte_array(self) -> Option<Vec<u8>> {
        match self {
            NbtTag::ByteArray(byte_array) => Some(byte_array),
            _ => None,
        }
    }

    pub fn string(&self) -> Option<&Mutf8Str> {
        match self {
            NbtTag::String(string) => Some(string),
            _ => None,
        }
    }
    pub fn string_mut(&mut self) -> Option<&mut Mutf8String> {
        match self {
            NbtTag::String(string) => Some(string),
            _ => None,
        }
    }
    pub fn into_string(self) -> Option<Mutf8String> {
        match self {
            NbtTag::String(string) => Some(string),
            _ => None,
        }
    }

    pub fn list(&self) -> Option<&NbtList> {
        match self {
            NbtTag::List(list) => Some(list),
            _ => None,
        }
    }
    pub fn list_mut(&mut self) -> Option<&mut NbtList> {
        match self {
            NbtTag::List(list) => Some(list),
            _ => None,
        }
    }
    pub fn into_list(self) -> Option<NbtList> {
        match self {
            NbtTag::List(list) => Some(list),
            _ => None,
        }
    }

    pub fn compound(&self) -> Option<&NbtCompound> {
        match self {
            NbtTag::Compound(compound) => Some(compound),
            _ => None,
        }
    }
    pub fn compound_mut(&mut self) -> Option<&mut NbtCompound> {
        match self {
            NbtTag::Compound(compound) => Some(compound),
            _ => None,
        }
    }
    pub fn into_compound(self) -> Option<NbtCompound> {
        match self {
            NbtTag::Compound(compound) => Some(compound),
            _ => None,
        }
    }

    pub fn int_array(&self) -> Option<&[i32]> {
        match self {
            NbtTag::IntArray(int_array) => Some(int_array),
            _ => None,
        }
    }
    pub fn int_array_mut(&mut self) -> Option<&mut Vec<i32>> {
        match self {
            NbtTag::IntArray(int_array) => Some(int_array),
            _ => None,
        }
    }
    pub fn into_int_array(self) -> Option<Vec<i32>> {
        match self {
            NbtTag::IntArray(int_array) => Some(int_array),
            _ => None,
        }
    }

    pub fn long_array(&self) -> Option<&[i64]> {
        match self {
            NbtTag::LongArray(long_array) => Some(long_array),
            _ => None,
        }
    }
    pub fn long_array_mut(&mut self) -> Option<&mut Vec<i64>> {
        match self {
            NbtTag::LongArray(long_array) => Some(long_array),
            _ => None,
        }
    }
    pub fn into_long_array(self) -> Option<Vec<i64>> {
        match self {
            NbtTag::LongArray(long_array) => Some(long_array),
            _ => None,
        }
    }
}

impl From<NbtCompound> for BaseNbt {
    fn from(tag: NbtCompound) -> Self {
        Self {
            name: Mutf8String::from(""),
            tag,
        }
    }
}
impl From<Nbt> for NbtTag {
    fn from(value: Nbt) -> Self {
        match value {
            Nbt::Some(nbt) => NbtTag::Compound(nbt.tag),
            Nbt::None => NbtTag::Compound(NbtCompound::new()),
        }
    }
}
impl From<NbtTag> for NbtCompound {
    /// Convert `NbtTag` to `NbtCompound`.
    ///
    /// Non-compound tags and compounds tags with only one empty string key are
    /// wrapped in a compound with an empty string key
    fn from(tag: NbtTag) -> Self {
        match tag {
            NbtTag::Compound(compound) if !(compound.len() == 1 && compound.contains("")) => {
                compound
            }
            tag => NbtCompound {
                values: vec![(Mutf8String::from(""), tag)],
            },
        }
    }
}
impl From<NbtList> for NbtTag {
    fn from(l: NbtList) -> Self {
        Self::List(l)
    }
}
impl From<NbtCompound> for NbtTag {
    fn from(c: NbtCompound) -> Self {
        Self::Compound(c)
    }
}
impl<const N: usize, T: Into<NbtTag>> From<[T; N]> for NbtTag {
    fn from(value: [T; N]) -> Self {
        NbtList::from(value).into()
    }
}
impl From<&str> for NbtTag {
    fn from(s: &str) -> Self {
        Self::String(Mutf8String::from(s))
    }
}
impl From<i32> for NbtTag {
    fn from(i: i32) -> Self {
        Self::Int(i)
    }
}
impl From<i64> for NbtTag {
    fn from(i: i64) -> Self {
        Self::Long(i)
    }
}
impl From<f32> for NbtTag {
    fn from(f: f32) -> Self {
        Self::Float(f)
    }
}
impl From<f64> for NbtTag {
    fn from(f: f64) -> Self {
        Self::Double(f)
    }
}

impl<const N: usize, K: Into<Mutf8String>> From<[(K, NbtTag); N]> for NbtTag {
    fn from(a: [(K, NbtTag); N]) -> Self {
        NbtCompound::from(a).into()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use byteorder::{BE, WriteBytesExt};
    use flate2::read::GzDecoder;

    use super::*;
    use crate::{ToNbtTag, common::MAX_DEPTH};

    #[test]
    fn hello_world() {
        let nbt = super::read(&mut Cursor::new(include_bytes!(
            "../../tests/hello_world.nbt"
        )))
        .unwrap()
        .unwrap();

        assert_eq!(
            nbt.string("name"),
            Some(Mutf8Str::from_str("Bananrama").as_ref())
        );
        assert_eq!(nbt.name().to_str(), "hello world");
    }

    #[test]
    fn simple_player() {
        let src = include_bytes!("../../tests/simple_player.dat").to_vec();
        let mut src_slice = src.as_slice();
        let mut decoded_src_decoder = GzDecoder::new(&mut src_slice);
        let mut decoded_src = Vec::new();
        decoded_src_decoder.read_to_end(&mut decoded_src).unwrap();
        let nbt = super::read(&mut Cursor::new(&decoded_src))
            .unwrap()
            .unwrap();

        assert_eq!(nbt.int("PersistentId"), Some(1946940766));
        assert_eq!(nbt.list("Rotation").unwrap().floats().unwrap().len(), 2);
    }

    #[test]
    fn complex_player() {
        let src = include_bytes!("../../tests/complex_player.dat").to_vec();
        let mut src_slice = src.as_slice();
        let mut decoded_src_decoder = GzDecoder::new(&mut src_slice);
        let mut decoded_src = Vec::new();
        decoded_src_decoder.read_to_end(&mut decoded_src).unwrap();
        let nbt = super::read(&mut Cursor::new(&decoded_src))
            .unwrap()
            .unwrap();

        assert_eq!(nbt.float("foodExhaustionLevel").unwrap() as u32, 2);
        assert_eq!(nbt.list("Rotation").unwrap().floats().unwrap().len(), 2);
    }

    #[test]
    fn read_write_complex_player() {
        let src = include_bytes!("../../tests/complex_player.dat").to_vec();
        let mut src_slice = src.as_slice();
        let mut decoded_src_decoder = GzDecoder::new(&mut src_slice);
        let mut decoded_src = Vec::new();
        decoded_src_decoder.read_to_end(&mut decoded_src).unwrap();
        let nbt = super::read(&mut Cursor::new(&decoded_src))
            .unwrap()
            .unwrap();

        let mut out = Vec::new();
        nbt.write(&mut out);
        let nbt = super::read(&mut Cursor::new(&out)).unwrap().unwrap();

        assert_eq!(nbt.float("foodExhaustionLevel").unwrap() as u32, 2);
        assert_eq!(nbt.list("Rotation").unwrap().floats().unwrap().len(), 2);
    }

    #[test]
    fn inttest_1023() {
        let nbt = super::read(&mut Cursor::new(include_bytes!(
            "../../tests/inttest1023.nbt"
        )))
        .unwrap()
        .unwrap();

        let ints = nbt.list("").unwrap().ints().unwrap();

        for (i, &item) in ints.iter().enumerate() {
            assert_eq!(i as i32, item);
        }
        assert_eq!(ints.len(), 1023);
    }

    #[test]
    fn inttest_1024() {
        let mut data = Vec::new();
        data.write_u8(COMPOUND_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(LIST_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(INT_ID).unwrap();
        data.write_i32::<BE>(1024).unwrap();
        for i in 0..1024 {
            data.write_i32::<BE>(i).unwrap();
        }
        data.write_u8(END_ID).unwrap();

        let nbt = super::read(&mut Cursor::new(&data)).unwrap().unwrap();
        let ints = nbt.list("").unwrap().ints().unwrap();
        for (i, &item) in ints.iter().enumerate() {
            assert_eq!(i as i32, item);
        }
        assert_eq!(ints.len(), 1024);
    }

    #[test]
    fn inttest_1021() {
        let mut data = Vec::new();
        data.write_u8(COMPOUND_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(LIST_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(INT_ID).unwrap();
        data.write_i32::<BE>(1021).unwrap();
        for i in 0..1021 {
            data.write_i32::<BE>(i).unwrap();
        }
        data.write_u8(END_ID).unwrap();

        let nbt = super::read(&mut Cursor::new(&data)).unwrap().unwrap();
        let ints = nbt.list("").unwrap().ints().unwrap();
        for (i, &item) in ints.iter().enumerate() {
            assert_eq!(i as i32, item);
        }
        assert_eq!(ints.len(), 1021);
    }

    #[test]
    fn longtest_1023() {
        let mut data = Vec::new();
        data.write_u8(COMPOUND_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(LIST_ID).unwrap();
        data.write_u16::<BE>(0).unwrap();
        data.write_u8(LONG_ID).unwrap();
        data.write_i32::<BE>(1023).unwrap();
        for i in 0..1023 {
            data.write_i64::<BE>(i).unwrap();
        }
        data.write_u8(END_ID).unwrap();

        let nbt = super::read(&mut Cursor::new(&data)).unwrap().unwrap();
        let ints = nbt.list("").unwrap().longs().unwrap();
        for (i, &item) in ints.iter().enumerate() {
            assert_eq!(i as i64, item);
        }
        assert_eq!(ints.len(), 1023);
    }

    #[test]
    fn equals_can_fail() {
        let src = include_bytes!("../../tests/complex_player.dat").to_vec();
        let mut src_slice = src.as_slice();
        let mut decoded_src_decoder = GzDecoder::new(&mut src_slice);
        let mut decoded_src = Vec::new();
        decoded_src_decoder.read_to_end(&mut decoded_src).unwrap();
        let nbt = super::read(&mut Cursor::new(&decoded_src))
            .unwrap()
            .unwrap()
            .as_compound();
        let mut modified_nbt = nbt.clone();
        modified_nbt.insert("foodExhaustionLevel", 2.0f32);

        assert_ne!(nbt, modified_nbt);
    }

    #[test]
    fn write_compound() {
        let nbt = BaseNbt {
            name: "".into(),
            tag: NbtCompound { values: vec![] },
        };
        BaseNbt::write_unnamed(&nbt, &mut Vec::new());
    }

    /// The stack size of a thread that didn't ask for another one, which is
    /// what a Tokio worker has.
    const DEFAULT_THREAD_STACK: usize = 2 * 1024 * 1024;

    /// Run `f` on a thread whose stack has `stack_size` bytes.
    fn on_thread_with_stack<T: Send + 'static>(
        stack_size: usize,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        std::thread::Builder::new()
            .stack_size(stack_size)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    /// The body of a compound that holds a chain of `depth` compounds, each
    /// the only tag of the one before it.
    fn nested_compounds(depth: usize) -> Vec<u8> {
        let mut data = Vec::new();
        for _ in 0..depth {
            data.extend_from_slice(&[COMPOUND_ID, 0, 1, b'a']);
        }
        // the END of each compound and of the outermost one
        data.extend(std::iter::repeat_n(END_ID, depth + 1));
        data
    }

    /// A list tag that holds a chain of `depth` lists, each the only item of
    /// the one before it. The innermost one is a list of ints.
    fn nested_lists(depth: usize) -> Vec<u8> {
        let mut data = vec![LIST_ID];
        for _ in 0..depth {
            data.extend_from_slice(&[LIST_ID, 0, 0, 0, 1]);
        }
        data.extend_from_slice(&[INT_ID, 0, 0, 0, 2, 0, 0, 0, 5, 0, 0, 0, 6]);
        data
    }

    /// The body of a compound that holds a chain of `pairs` lists of two
    /// compounds. The first compound of each list is empty and the second one
    /// holds the next list.
    fn nested_compound_lists(pairs: usize) -> Vec<u8> {
        let mut data = Vec::new();
        for _ in 0..pairs {
            data.extend_from_slice(&[LIST_ID, 0, 1, b'l', COMPOUND_ID, 0, 0, 0, 2, END_ID]);
        }
        data.extend_from_slice(&[BYTE_ID, 0, 1, b'b', 7]);
        // the END of the second compound of each list and of the outermost one
        data.extend(std::iter::repeat_n(END_ID, pairs + 1));
        data
    }

    fn read_compound_body(data: &[u8]) -> Result<NbtCompound, Error> {
        let mut cursor = Cursor::new(data);
        let compound = super::read_compound(&mut cursor)?;
        assert_eq!(cursor.position(), data.len() as u64);
        Ok(compound)
    }
    fn read_whole_tag(data: &[u8]) -> Result<NbtTag, Error> {
        let mut cursor = Cursor::new(data);
        let tag = super::read_tag(&mut cursor)?;
        assert_eq!(cursor.position(), data.len() as u64);
        Ok(tag)
    }

    /// How many compounds deep a chain of compounds in a compound goes.
    fn compound_chain_len(mut compound: &NbtCompound) -> usize {
        let mut len = 0;
        while let Some(inner) = compound.compound("a") {
            compound = inner;
            len += 1;
        }
        assert!(compound.is_empty());
        len
    }

    /// The deepest NBT that is accepted, and the shallowest that isn't, are
    /// what they were when reading recursed: a compound or a list can be
    /// inside at most `MAX_DEPTH` others.
    #[test]
    fn depth_limit() {
        // more than enough stack for anything recursive that this does (dropping, for one)
        on_thread_with_stack(64 * 1024 * 1024, || {
            // a compound that is read by itself is at depth 0
            let compound = read_compound_body(&nested_compounds(MAX_DEPTH)).unwrap();
            assert_eq!(compound_chain_len(&compound), MAX_DEPTH);
            assert_eq!(
                read_compound_body(&nested_compounds(MAX_DEPTH + 1)),
                Err(Error::MaxDepthExceeded)
            );

            // and the same compound as a tag is at depth 1
            let as_tag = |depth| [&[COMPOUND_ID][..], &nested_compounds(depth)].concat();
            let tag = read_whole_tag(&as_tag(MAX_DEPTH - 1)).unwrap();
            assert_eq!(compound_chain_len(tag.compound().unwrap()), MAX_DEPTH - 1);
            assert_eq!(
                read_whole_tag(&as_tag(MAX_DEPTH)),
                Err(Error::MaxDepthExceeded)
            );

            // a list tag is at depth 1 too, whatever it's a list of
            let tag = read_whole_tag(&nested_lists(MAX_DEPTH - 1)).unwrap();
            let mut list = tag.list().unwrap();
            let mut len = 0;
            while let NbtList::List(lists) = list {
                assert_eq!(lists.len(), 1);
                list = &lists[0];
                len += 1;
            }
            assert_eq!(len, MAX_DEPTH - 1);
            assert_eq!(list, &NbtList::Int(vec![5, 6]));
            assert_eq!(
                read_whole_tag(&nested_lists(MAX_DEPTH)),
                Err(Error::MaxDepthExceeded)
            );

            // each list and each compound in it is one deeper
            let compound = read_compound_body(&nested_compound_lists(MAX_DEPTH / 2)).unwrap();
            let mut inner = &compound;
            let mut pairs = 0;
            while let Some(list) = inner.list("l") {
                let compounds = list.compounds().unwrap();
                assert_eq!(compounds.len(), 2);
                assert!(compounds[0].is_empty());
                inner = &compounds[1];
                pairs += 1;
            }
            assert_eq!(pairs, MAX_DEPTH / 2);
            assert_eq!(inner.byte("b"), Some(7));
            assert_eq!(
                read_compound_body(&nested_compound_lists(MAX_DEPTH / 2 + 1)),
                Err(Error::MaxDepthExceeded)
            );
        });
    }

    /// Reading doesn't use more of the call stack for deeper NBT: the deepest
    /// NBT of each shape, and the one that is a level too deep (up to its
    /// error), are read on a stack of 64 KiB. Reading recursively took more
    /// than 1.5 MiB of stack for the chain of compounds in a debug build.
    #[test]
    fn reading_does_not_recurse() {
        let read = on_thread_with_stack(64 * 1024, || {
            assert!(read_compound_body(&nested_compounds(MAX_DEPTH + 1)).is_err());
            assert!(read_whole_tag(&nested_lists(MAX_DEPTH)).is_err());
            assert!(read_compound_body(&nested_compound_lists(MAX_DEPTH / 2 + 1)).is_err());

            (
                read_compound_body(&nested_compounds(MAX_DEPTH)).unwrap(),
                read_whole_tag(&nested_lists(MAX_DEPTH - 1)).unwrap(),
                read_compound_body(&nested_compound_lists(MAX_DEPTH / 2)).unwrap(),
            )
        });
        // dropping is recursive, so what was read is dropped here and not on the small stack
        drop(read);
    }

    /// The deepest NBT of each shape is read, written, cloned, compared and
    /// dropped on the stack of an ordinary thread.
    #[test]
    fn deepest_nbt_on_a_default_stack() {
        on_thread_with_stack(DEFAULT_THREAD_STACK, || {
            let compounds = read_compound_body(&nested_compounds(MAX_DEPTH)).unwrap();
            let lists = read_whole_tag(&nested_lists(MAX_DEPTH - 1)).unwrap();
            let compound_lists = read_compound_body(&nested_compound_lists(MAX_DEPTH / 2)).unwrap();

            // a root with a name, and one without
            let named = [&[COMPOUND_ID, 0, 0][..], &nested_compounds(MAX_DEPTH)].concat();
            let nbt = super::read(&mut Cursor::new(&named)).unwrap();
            assert_eq!(*nbt.unwrap(), compounds);
            let unnamed = [&[COMPOUND_ID][..], &nested_compounds(MAX_DEPTH)].concat();
            let nbt = super::read_unnamed(&mut Cursor::new(&unnamed)).unwrap();
            assert_eq!(*nbt.unwrap(), compounds);

            // writing, cloning, comparing and dropping do recurse, with frames that are small
            // enough for this stack
            let mut written = Vec::new();
            compounds.write(&mut written);
            assert_eq!(written, nested_compounds(MAX_DEPTH));
            let mut written = Vec::new();
            lists.write(&mut written);
            assert_eq!(written, nested_lists(MAX_DEPTH - 1));
            let mut written = Vec::new();
            compound_lists.write(&mut written);
            assert_eq!(written, nested_compound_lists(MAX_DEPTH / 2));

            assert_eq!(compounds.clone(), compounds);
            assert_eq!(lists.clone(), lists);
            assert_eq!(compound_lists.clone(), compound_lists);
        });
    }

    /// An error in the middle of a deep NBT drops what was read so far.
    #[test]
    fn truncated_nested_nbt_is_an_error() {
        on_thread_with_stack(DEFAULT_THREAD_STACK, || {
            for data in [
                nested_compounds(MAX_DEPTH),
                nested_compound_lists(MAX_DEPTH / 2),
                [
                    &[LIST_ID, 0, 1, b'l'][..],
                    &nested_lists(MAX_DEPTH - 1)[1..],
                    &[END_ID],
                ]
                .concat(),
            ] {
                assert!(read_compound_body(&data).is_ok());
                for len in (0..data.len()).step_by(7) {
                    let mut cursor = Cursor::new(&data[..len]);
                    assert!(super::read_compound(&mut cursor).is_err(), "{len}");
                    assert!(cursor.position() <= len as u64);
                }
            }
            // a tag type that doesn't exist, at the bottom
            let mut data = nested_compounds(MAX_DEPTH - 1);
            data.truncate((MAX_DEPTH - 1) * 4);
            data.extend_from_slice(&[13, 0, 0]);
            assert_eq!(read_compound_body(&data), Err(Error::UnknownTagId(13)));
        });
    }

    /// Compounds of every small size are read whole, wherever they are, and
    /// an empty one holds no allocation.
    #[test]
    fn compounds_of_every_small_size() {
        /// The tags of a compound with `len` ints, and its END.
        fn compound_body(len: usize) -> Vec<u8> {
            let mut data = Vec::new();
            for i in 0..len {
                data.extend_from_slice(&[INT_ID, 0, 1, b'a' + i as u8]);
                data.write_i32::<BE>(i as i32).unwrap();
            }
            data.push(END_ID);
            data
        }
        fn expected(len: usize) -> NbtCompound {
            NbtCompound::from_values(
                (0..len)
                    .map(|i| {
                        let name = Mutf8String::from_vec(vec![b'a' + i as u8]);
                        (name, NbtTag::Int(i as i32))
                    })
                    .collect(),
            )
        }

        let empty = read_compound_body(&compound_body(0)).unwrap();
        assert_eq!(empty.values.capacity(), 0);

        for len in 0..=20 {
            // the root
            let body = compound_body(len);
            assert_eq!(read_compound_body(&body).unwrap(), expected(len), "{len}");
            for cut in 0..body.len() {
                assert!(super::read_compound(&mut Cursor::new(&body[..cut])).is_err());
            }

            // in a compound, with a tag after it
            let mut data = vec![COMPOUND_ID, 0, 1, b'c'];
            data.extend_from_slice(&body);
            data.extend_from_slice(&[BYTE_ID, 0, 1, b'b', 7, END_ID]);
            let outer = read_compound_body(&data).unwrap();
            assert_eq!(outer.compound("c"), Some(&expected(len)), "{len}");
            assert_eq!(outer.byte("b"), Some(7));

            // in a list, where the compounds after the first start with the
            // size of the one before
            let mut data = vec![LIST_ID, COMPOUND_ID, 0, 0, 0, 3];
            data.extend_from_slice(&body);
            data.extend_from_slice(&compound_body(20 - len));
            data.extend_from_slice(&body);
            let list = vec![expected(len), expected(20 - len), expected(len)];
            assert_eq!(
                read_whole_tag(&data).unwrap(),
                NbtTag::List(NbtList::Compound(list)),
                "{len}"
            );
        }
    }

    #[test]
    fn test_convert_tag_to_compound() {
        assert_eq!(
            NbtCompound::from(1i32.to_nbt_tag()),
            NbtCompound::from_values(vec![(Mutf8String::from(""), 1i32.to_nbt_tag())])
        );

        let compound =
            NbtCompound::from_values(vec![(Mutf8String::from("key"), 1i32.to_nbt_tag())]);
        assert_eq!(NbtCompound::from(compound.clone().to_nbt_tag()), compound);

        let compound = NbtCompound::from_values(vec![(Mutf8String::from(""), 1i32.to_nbt_tag())]);
        assert_eq!(
            NbtCompound::from(compound.clone().to_nbt_tag()),
            NbtCompound::from_values(vec![(Mutf8String::from(""), compound.to_nbt_tag())])
        )
    }
}
