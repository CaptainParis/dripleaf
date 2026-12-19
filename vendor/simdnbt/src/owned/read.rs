//! Reading owned NBT without recursion.
//!
//! Compounds and lists can be nested [`MAX_DEPTH`] deep. A reader that calls
//! itself for each level needs a few kilobytes of stack per level in a debug
//! build, which adds up to most of the 2 MiB stack of a thread that didn't ask
//! for a bigger one (a Tokio worker, for example). So the compounds and lists
//! that are being read are kept in a `Vec` instead, and the depth of the NBT
//! doesn't change how much of the call stack is used.

use std::mem;

use super::{NbtCompound, NbtList, NbtTag};
use crate::{
    common::{
        BYTE_ARRAY_ID, BYTE_ID, COMPOUND_ID, DOUBLE_ID, END_ID, FLOAT_ID, INT_ARRAY_ID, INT_ID,
        LIST_ID, LONG_ARRAY_ID, LONG_ID, MAX_DEPTH, SHORT_ID, STRING_ID, read_i8_array,
        read_int_array, read_long_array, read_string, read_u8_array, read_with_u32_length,
    },
    error::NonRootError,
    mutf8::Mutf8String,
    reader::Reader,
    swap_endianness::swap_endianness,
};

/// The number of tags that a compound has room for before anything is read
/// from it, unless there's a better guess.
///
/// It's 0, so that an empty compound doesn't allocate and the others get the
/// 4 tags that a `Vec` makes room for on its first push. Most compounds hold
/// no more than that (134 of the 165 compounds that aren't in a list, in the
/// NBT files in `tests/`), and room for a tag is 64 bytes.
const DEFAULT_COMPOUND_CAPACITY: usize = 0;

/// The most items that a list of arrays, strings, lists or compounds makes
/// room for before it has read them. The length is whatever the data says, so
/// this is an arbitrary number that prevents big allocations.
const MAX_LIST_PREALLOCATION: u32 = 128;

/// Read the tags of a compound up to its END. The compound itself is at depth
/// 0.
pub(super) fn read_compound(data: &mut Reader<'_>) -> Result<NbtCompound, NonRootError> {
    match read_nested(data, Partial::compound(DEFAULT_COMPOUND_CAPACITY), 0)? {
        NbtTag::Compound(compound) => Ok(compound),
        // network-safe: read_nested returns the root it was given once it's complete, and a
        // Partial::Compound becomes an NbtTag::Compound
        _ => unreachable!("the root is a compound"),
    }
}

/// Read the payload of a tag of the given type. A compound or a list is at
/// depth 1.
pub(super) fn read_tag(data: &mut Reader<'_>, tag_type: u8) -> Result<NbtTag, NonRootError> {
    const ROOT_DEPTH: usize = 1;

    match tag_type {
        COMPOUND_ID => read_nested(
            data,
            Partial::compound(DEFAULT_COMPOUND_CAPACITY),
            ROOT_DEPTH,
        ),
        LIST_ID => match start_list(data)? {
            ListStart::Whole(list) => Ok(NbtTag::List(list)),
            ListStart::Nested(root) => read_nested(data, root, ROOT_DEPTH),
        },
        _ => read_leaf(data, tag_type),
    }
}

/// A compound or a list that hasn't been read to its end, because one of its
/// items is a compound or a list too.
enum Partial {
    /// A compound, and the tags that were read from it.
    Compound(Vec<(Mutf8String, NbtTag)>),
    /// A list of compounds.
    Compounds {
        compounds: Vec<NbtCompound>,
        /// How many compounds haven't been started.
        remaining: u32,
        /// The capacity that the next compound starts with. The compounds of
        /// a list tend to have the same tags, so this is the size of the last
        /// one.
        next_capacity: usize,
    },
    /// A list of lists.
    Lists {
        lists: Vec<NbtList>,
        /// How many lists haven't been started.
        remaining: u32,
    },
}

/// A [`Partial`] and where it goes once it's complete.
struct Frame {
    /// The name of the tag that this is the value of. It's empty, and not
    /// used, unless this is directly in a compound.
    name: Mutf8String,
    partial: Partial,
}

/// A list whose element type and length were read.
enum ListStart {
    /// A list that holds no compounds or lists, read to its end.
    Whole(NbtList),
    /// A list of compounds or of lists, none of which were read yet.
    Nested(Partial),
}

/// Read the rest of `root`, which is `root_depth` deep, and everything in it.
///
/// Returns `root` as a tag: an [`NbtTag::Compound`] for a
/// [`Partial::Compound`], and an [`NbtTag::List`] otherwise.
fn read_nested(
    data: &mut Reader<'_>,
    root: Partial,
    root_depth: usize,
) -> Result<NbtTag, NonRootError> {
    // The compound or list that is being read, and the ones that it is nested in (outermost
    // first), which wait for it. An error drops them all, with what they hold.
    let mut current = Frame {
        name: Mutf8String::default(),
        partial: root,
    };
    let mut parents: Vec<Frame> = Vec::new();

    loop {
        // what's in `current` is one deeper than it
        let child_depth = root_depth + parents.len() + 1;
        if let Some(child) = current.partial.read_until_nested(data, child_depth)? {
            parents.push(mem::replace(&mut current, child));
            continue;
        }

        // `current` is complete, so it goes into what it is nested in
        let tag = current.partial.into_tag();
        let Some(mut parent) = parents.pop() else {
            return Ok(tag);
        };
        parent.partial.push(current.name, tag);
        current = parent;
    }
}

impl Partial {
    fn compound(capacity: usize) -> Self {
        Partial::Compound(Vec::with_capacity(capacity))
    }

    /// Read items until one of them is itself a compound or a list of
    /// compounds or lists, and return that one for it to be read first.
    /// It is to be [pushed](Self::push) here when it's complete.
    ///
    /// Returns `None` when this is complete instead.
    ///
    /// `child_depth` is the depth of the items, which is an error if it's
    /// more than [`MAX_DEPTH`] and one of them is a compound or a list.
    fn read_until_nested(
        &mut self,
        data: &mut Reader<'_>,
        child_depth: usize,
    ) -> Result<Option<Frame>, NonRootError> {
        match self {
            Partial::Compound(values) => loop {
                let tag_type = data.read_u8()?;
                if tag_type == END_ID {
                    return Ok(None);
                }
                let name = read_string(data)?.to_owned();
                let tag = match tag_type {
                    COMPOUND_ID => {
                        check_depth(child_depth)?;
                        let partial = Partial::compound(DEFAULT_COMPOUND_CAPACITY);
                        return Ok(Some(Frame { name, partial }));
                    }
                    LIST_ID => {
                        check_depth(child_depth)?;
                        match start_list(data)? {
                            ListStart::Whole(list) => NbtTag::List(list),
                            ListStart::Nested(partial) => return Ok(Some(Frame { name, partial })),
                        }
                    }
                    _ => read_leaf(data, tag_type)?,
                };
                values.push((name, tag));
            },
            Partial::Compounds {
                remaining,
                next_capacity,
                ..
            } => {
                if *remaining == 0 {
                    return Ok(None);
                }
                *remaining -= 1;
                check_depth(child_depth)?;
                Ok(Some(Frame {
                    name: Mutf8String::default(),
                    partial: Partial::compound(*next_capacity),
                }))
            }
            Partial::Lists { lists, remaining } => {
                while *remaining > 0 {
                    *remaining -= 1;
                    check_depth(child_depth)?;
                    match start_list(data)? {
                        ListStart::Whole(list) => lists.push(list),
                        ListStart::Nested(partial) => {
                            let name = Mutf8String::default();
                            return Ok(Some(Frame { name, partial }));
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    /// Add an item that [`Self::read_until_nested`] returned, now that it's
    /// complete. `name` is the name of its [`Frame`].
    fn push(&mut self, name: Mutf8String, tag: NbtTag) {
        match (self, tag) {
            (Partial::Compound(values), tag) => values.push((name, tag)),
            (
                Partial::Compounds {
                    compounds,
                    next_capacity,
                    ..
                },
                NbtTag::Compound(compound),
            ) => {
                *next_capacity = compound.len();
                compounds.push(compound);
            }
            (Partial::Lists { lists, .. }, NbtTag::List(list)) => lists.push(list),
            // network-safe: read_until_nested only returns a compound for a list of compounds
            // and a list for a list of lists, and into_tag keeps them a compound and a list
            _ => unreachable!("a list only holds items of its own type"),
        }
    }

    /// The tag that this is, once it's complete.
    fn into_tag(self) -> NbtTag {
        match self {
            Partial::Compound(values) => NbtTag::Compound(NbtCompound { values }),
            Partial::Compounds { compounds, .. } => NbtTag::List(NbtList::Compound(compounds)),
            Partial::Lists { lists, .. } => NbtTag::List(NbtList::List(lists)),
        }
    }
}

/// The error for a compound or a list that is nested too deep.
#[inline]
fn check_depth(depth: usize) -> Result<(), NonRootError> {
    if depth > MAX_DEPTH {
        Err(NonRootError::max_depth_exceeded())
    } else {
        Ok(())
    }
}

/// Read the payload of a tag that is neither a compound nor a list.
#[inline(always)]
fn read_leaf(data: &mut Reader<'_>, tag_type: u8) -> Result<NbtTag, NonRootError> {
    Ok(match tag_type {
        BYTE_ID => NbtTag::Byte(data.read_i8()?),
        SHORT_ID => NbtTag::Short(data.read_i16()?),
        INT_ID => NbtTag::Int(data.read_i32()?),
        LONG_ID => NbtTag::Long(data.read_i64()?),
        FLOAT_ID => NbtTag::Float(data.read_f32()?),
        DOUBLE_ID => NbtTag::Double(data.read_f64()?),
        BYTE_ARRAY_ID => NbtTag::ByteArray(read_with_u32_length(data, 1)?.to_owned()),
        STRING_ID => NbtTag::String(read_string(data)?.to_owned()),
        INT_ARRAY_ID => NbtTag::IntArray(read_int_array(data)?.to_vec()),
        LONG_ARRAY_ID => NbtTag::LongArray(read_long_array(data)?.to_vec()),
        _ => return Err(NonRootError::unknown_tag_id(tag_type)),
    })
}

/// Read a list's element type and length, and its items unless they are
/// compounds or lists.
fn start_list(data: &mut Reader<'_>) -> Result<ListStart, NonRootError> {
    let tag_type = data.read_u8()?;
    Ok(ListStart::Whole(match tag_type {
        END_ID => {
            data.skip(4)?;
            NbtList::Empty
        }
        BYTE_ID => NbtList::Byte(read_i8_array(data)?.to_owned()),
        SHORT_ID => NbtList::Short(swap_endianness(read_with_u32_length(data, 2)?)),
        INT_ID => NbtList::Int(swap_endianness(read_with_u32_length(data, 4)?)),
        LONG_ID => NbtList::Long(swap_endianness(read_with_u32_length(data, 8)?)),
        FLOAT_ID => NbtList::Float(swap_endianness(read_with_u32_length(data, 4)?)),
        DOUBLE_ID => NbtList::Double(swap_endianness(read_with_u32_length(data, 8)?)),
        BYTE_ARRAY_ID => {
            NbtList::ByteArray(read_items(data, |data| Ok(read_u8_array(data)?.to_vec()))?)
        }
        STRING_ID => NbtList::String(read_items(data, |data| Ok(read_string(data)?.to_owned()))?),
        LIST_ID => {
            let (lists, remaining) = start_items(data)?;
            return Ok(ListStart::Nested(Partial::Lists { lists, remaining }));
        }
        COMPOUND_ID => {
            let (compounds, remaining) = start_items(data)?;
            return Ok(ListStart::Nested(Partial::Compounds {
                compounds,
                remaining,
                next_capacity: DEFAULT_COMPOUND_CAPACITY,
            }));
        }
        INT_ARRAY_ID => {
            NbtList::IntArray(read_items(data, |data| Ok(read_int_array(data)?.to_vec()))?)
        }
        LONG_ARRAY_ID => {
            NbtList::LongArray(read_items(
                data,
                |data| Ok(read_long_array(data)?.to_vec()),
            )?)
        }
        _ => return Err(NonRootError::unknown_tag_id(tag_type)),
    }))
}

/// Read the length of a list, and make room for its items.
fn start_items<T>(data: &mut Reader<'_>) -> Result<(Vec<T>, u32), NonRootError> {
    let length = data.read_u32()?;
    let items = Vec::with_capacity(length.min(MAX_LIST_PREALLOCATION) as usize);
    Ok((items, length))
}

/// Read the length of a list and then each of its items with `read_item`.
fn read_items<'a, T>(
    data: &mut Reader<'a>,
    read_item: impl Fn(&mut Reader<'a>) -> Result<T, NonRootError>,
) -> Result<Vec<T>, NonRootError> {
    let (mut items, length) = start_items(data)?;
    for _ in 0..length {
        items.push(read_item(data)?);
    }
    Ok(items)
}
