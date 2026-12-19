use std::{
    io::Cursor,
    marker::PhantomData,
    mem,
    ops::{Deref, DerefMut},
};

use crate::error::UnexpectedEofError;

pub struct Reader<'a> {
    pub cur: *const u8,
    /// pointer to after the last byte (so remaining=end-cur)
    end: *const u8,

    _marker: PhantomData<&'a ()>,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Self {
            cur: data.as_ptr(),
            end: unsafe { data.as_ptr().add(data.len()) },
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn end_addr(&self) -> usize {
        self.end as usize
    }

    /// The number of bytes that haven't been read yet.
    #[inline]
    pub fn remaining(&self) -> usize {
        // cur is never past end (every read and skip checks this before it moves cur), so this
        // doesn't underflow
        self.end as usize - self.cur as usize
    }

    /// Check that `size` more bytes can be read.
    ///
    /// This compares `size` with the number of bytes that are left instead
    /// of computing where the read would end, which overflows for a `size`
    /// that's large enough.
    #[inline]
    pub fn ensure_can_read(&self, size: usize) -> Result<(), UnexpectedEofError> {
        if size > self.remaining() {
            Err(UnexpectedEofError)
        } else {
            Ok(())
        }
    }

    /// Read a `T` without checking that there are enough bytes for it.
    ///
    /// # Safety
    ///
    /// There must be at least `size_of::<T>()` bytes left to read, and they
    /// must be a valid `T`.
    #[inline]
    pub unsafe fn read_type_unchecked<T>(&mut self) -> T {
        let value = unsafe { self.cur.cast::<T>().read_unaligned() };
        self.cur = unsafe { self.cur.add(mem::size_of::<T>()) };
        value
    }

    /// Read a `T`, which must be a type that every bit pattern is valid for.
    ///
    /// The position doesn't change if there aren't enough bytes left.
    #[inline]
    pub fn read_type<T: Copy>(&mut self) -> Result<T, UnexpectedEofError> {
        // This has to come before the pointer moves. A pointer that's past the end of the data
        // is undefined behavior to make, even if nothing reads from it, and ReaderFromCursor
        // would store it as the Cursor's position.
        self.ensure_can_read(mem::size_of::<T>())?;
        // SAFETY: we just checked that there are enough bytes
        Ok(unsafe { self.read_type_unchecked() })
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, UnexpectedEofError> {
        self.read_type()
    }
    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, UnexpectedEofError> {
        self.read_u8().map(|x| x as i8)
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, UnexpectedEofError> {
        self.read_type::<u16>().map(u16::to_be)
    }
    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, UnexpectedEofError> {
        self.read_u16().map(|x| x as i16)
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, UnexpectedEofError> {
        self.read_type::<u32>().map(u32::to_be)
    }
    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, UnexpectedEofError> {
        self.read_u32().map(|x| x as i32)
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, UnexpectedEofError> {
        self.read_type::<u64>().map(u64::to_be)
    }
    #[inline]
    pub fn read_i64(&mut self) -> Result<i64, UnexpectedEofError> {
        self.read_u64().map(|x| x as i64)
    }

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, UnexpectedEofError> {
        self.read_u32().map(f32::from_bits)
    }

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64, UnexpectedEofError> {
        self.read_u64().map(f64::from_bits)
    }

    /// Skip `size` bytes.
    ///
    /// The position doesn't change if there aren't that many bytes left.
    #[inline]
    pub fn skip(&mut self, size: usize) -> Result<(), UnexpectedEofError> {
        self.ensure_can_read(size)?;
        // SAFETY: we just checked that there are enough bytes
        unsafe { self.skip_unchecked(size) };
        Ok(())
    }

    /// Skip `size` bytes without checking that there are that many.
    ///
    /// # Safety
    ///
    /// There must be at least `size` bytes left to read.
    #[inline]
    pub unsafe fn skip_unchecked(&mut self, size: usize) {
        self.cur = unsafe { self.cur.add(size) };
    }

    #[inline]
    pub fn read_slice(&mut self, size: usize) -> Result<&'a [u8], UnexpectedEofError> {
        self.ensure_can_read(size)?;
        // SAFETY: we just checked that there are enough bytes
        let slice = unsafe { std::slice::from_raw_parts(self.cur, size) };
        unsafe { self.skip_unchecked(size) };
        Ok(slice)
    }
}

impl<'a> From<&'a [u8]> for Reader<'a> {
    fn from(data: &'a [u8]) -> Self {
        Self::new(data)
    }
}

pub struct ReaderFromCursor<'a: 'cursor, 'cursor> {
    reader: Reader<'a>,
    original_cursor: &'cursor mut Cursor<&'a [u8]>,
}

impl<'a, 'cursor> ReaderFromCursor<'a, 'cursor> {
    pub fn new(cursor: &'cursor mut Cursor<&'a [u8]>) -> Self {
        let data = cursor.get_ref();
        // A Cursor's position may be set past the end. Read that as no data (an EOF error)
        // instead of panicking. Drop then sets the position to the end.
        let start = (cursor.position() as usize).min(data.len());
        Self {
            // network-safe: start <= data.len() by the min above
            reader: Reader::new(data[start..].as_ref()),
            original_cursor: cursor,
        }
    }
}
impl Drop for ReaderFromCursor<'_, '_> {
    fn drop(&mut self) {
        // the reader's position is never past the end of the data, also after a failed read, so
        // neither is the position that the Cursor gets
        self.original_cursor.set_position(
            (self.reader.cur as usize - self.original_cursor.get_ref().as_ptr() as usize) as u64,
        );
    }
}

impl<'a> Deref for ReaderFromCursor<'a, '_> {
    type Target = Reader<'a>;

    fn deref(&self) -> &Self::Target {
        &self.reader
    }
}
impl DerefMut for ReaderFromCursor<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.reader
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_reads_keep_the_position() {
        let data = [1u8, 2, 3];
        let mut reader = Reader::new(&data);
        let start = reader.cur;

        assert!(reader.read_u32().is_err());
        assert!(reader.read_u64().is_err());
        assert!(reader.read_f64().is_err());
        assert_eq!(reader.cur, start);

        // what's there can still be read
        assert_eq!(reader.read_u16().ok(), Some(0x0102));
        assert!(reader.read_u16().is_err());
        assert_eq!(reader.read_u8().ok(), Some(3));
        assert!(reader.read_u8().is_err());
        assert_eq!(reader.cur, data.as_ptr_range().end);
    }

    #[test]
    fn failed_skips_keep_the_position() {
        let data = [1u8, 2, 3, 4];
        let mut reader = Reader::new(&data);
        let start = reader.cur;

        // sizes that reach past the data, and past the end of the address space
        for size in [5, 1 << 40, isize::MAX as usize, usize::MAX - 1, usize::MAX] {
            assert!(reader.skip(size).is_err(), "{size}");
            assert!(reader.ensure_can_read(size).is_err(), "{size}");
            assert!(reader.read_slice(size).is_err(), "{size}");
            assert_eq!(reader.cur, start);
        }

        assert!(reader.skip(4).is_ok());
        assert_eq!(reader.cur, data.as_ptr_range().end);
        assert!(reader.skip(0).is_ok());
        assert!(reader.skip(1).is_err());
        assert_eq!(reader.read_slice(0).ok(), Some(&[][..]));
    }

    #[test]
    fn empty_data() {
        let mut reader = Reader::new(&[]);
        assert!(reader.read_u8().is_err());
        assert!(reader.skip(1).is_err());
        assert!(reader.read_slice(usize::MAX).is_err());
        assert!(reader.ensure_can_read(0).is_ok());
    }

    #[test]
    fn cursor_position_stays_in_the_data() {
        let data = [0u8, 0, 0, 7, 9];
        let mut cursor = Cursor::new(&data[..]);
        cursor.set_position(2);
        {
            let mut reader = ReaderFromCursor::new(&mut cursor);
            assert_eq!(reader.read_u16().ok(), Some(7));
            // neither of these may move the position past the data
            assert!(reader.read_u64().is_err());
            assert!(reader.skip(usize::MAX).is_err());
        }
        assert_eq!(cursor.position(), 4);

        // a Cursor that's already past the end has nothing to read
        cursor.set_position(100);
        {
            let mut reader = ReaderFromCursor::new(&mut cursor);
            assert!(reader.read_u8().is_err());
        }
        assert_eq!(cursor.position(), data.len() as u64);
    }
}
