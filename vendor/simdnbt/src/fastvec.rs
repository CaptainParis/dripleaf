use std::{
    alloc::{self, Allocator, Layout},
    fmt::Debug,
    mem::{self, ManuallyDrop},
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};

/// A slightly faster (but more limited) append-only Vec.
///
/// Its allocation always has the layout of a `[T; capacity]` and comes from
/// `alloc`, like the allocation of a `Vec<T, A>`. The capacity is never zero.
#[derive(Debug)]
pub struct FastVec<T, A: Allocator = alloc::Global> {
    /// The next address we'll be writing to.
    cur: NonNull<T>,
    /// The last (probably uninitialized) element.
    end: NonNull<T>,
    /// The start of the vec.
    ptr: NonNull<u8>,

    alloc: A,
}

/// The same failure as a `Vec` whose capacity doesn't fit in memory.
#[cold]
fn capacity_overflow() -> ! {
    // network-safe: a FastVec that reaches this already holds more than isize::MAX / 2 bytes, and
    // sizes from network NBT are capped by the 2 MiB quota of check_network_nbt
    panic!("capacity overflow")
}

impl<T, A: Allocator> FastVec<T, A> {
    /// The layout of the allocation that holds `capacity` elements.
    #[inline]
    fn layout(capacity: usize) -> Layout {
        // the length and the capacity are distances between pointers, which a zero-sized type
        // doesn't have
        const {
            // network-safe: evaluated at compile time, for each T that a FastVec is made of
            assert!(
                mem::size_of::<T>() != 0,
                "FastVec can't hold zero-sized types"
            );
        }

        match Layout::array::<T>(capacity) {
            Ok(layout) => layout,
            Err(_) => capacity_overflow(),
        }
    }

    pub fn with_capacity_in(capacity: usize, alloc: A) -> Self {
        let capacity = capacity.max(1);

        let layout = Self::layout(capacity);
        let Ok(ptr) = alloc.allocate(layout) else {
            alloc::handle_alloc_error(layout)
        };
        let ptr = ptr.cast::<T>();
        // SAFETY: the allocation holds `capacity` elements
        let end = unsafe { ptr.add(capacity) };
        Self {
            cur: ptr,
            end,
            ptr: ptr.cast(),
            alloc,
        }
    }

    #[inline(always)]
    pub fn push(&mut self, element: T) {
        if self.cur == self.end {
            self.grow()
        }

        unsafe { self.push_unchecked(element) };
    }

    #[inline]
    pub unsafe fn push_unchecked(&mut self, element: T) {
        debug_assert!(self.cur != self.end);

        unsafe { self.cur.write(element) };
        self.cur = unsafe { self.cur.add(1) };
    }

    /// Double the capacity.
    #[inline]
    fn grow(&mut self) {
        let Some(new_cap) = self.capacity().checked_mul(2) else {
            capacity_overflow()
        };
        self.grow_to(new_cap);
    }

    /// Move the elements to an allocation that holds `new_cap` of them, which
    /// must not be less than the current capacity.
    fn grow_to(&mut self, new_cap: usize) {
        let old_cap = self.capacity();
        debug_assert!(new_cap >= old_cap);
        let len = self.len();

        let new_layout = Self::layout(new_cap);
        // SAFETY: self.ptr is an allocation of self.alloc with the layout of `old_cap` elements
        // (the invariant of this type), and the new layout has the same alignment and isn't
        // smaller
        let new_ptr = unsafe { self.alloc.grow(self.ptr, Self::layout(old_cap), new_layout) };
        let Ok(new_ptr) = new_ptr else {
            alloc::handle_alloc_error(new_layout)
        };

        let base = new_ptr.cast::<T>();
        self.ptr = base.cast();
        // update cur in case the ptr changed
        self.cur = unsafe { base.add(len) };
        // and end has to be updated anyways since we're updating the capacity
        self.end = unsafe { base.add(new_cap) };
    }

    #[inline]
    pub fn len(&self) -> usize {
        unsafe { self.cur.offset_from(self.ptr.cast()) as usize }
    }
    #[inline]
    fn capacity(&self) -> usize {
        unsafe { self.end.offset_from(self.ptr.cast()) as usize }
    }

    #[inline]
    pub unsafe fn get_unchecked_mut(&mut self, index: usize) -> &mut T {
        debug_assert!(index < self.len());
        unsafe { self.ptr.cast::<T>().add(index).as_mut() }
    }

    #[inline]
    pub fn as_ptr(&self) -> *const T {
        self.ptr.cast().as_ptr()
    }

    pub fn extend_from_slice(&mut self, slice: &[T])
    where
        T: Copy,
    {
        self.reserve(slice.len());
        unsafe { self.extend_from_slice_unchecked(slice) };
    }

    /// Extend your FastVec with a slice without checking if it has enough
    /// capacity.
    ///
    /// This optimization is barely measurable, but it does make it slightly
    /// faster!
    ///
    /// # Safety
    ///
    /// You must reserve enough capacity in the Vec before calling this
    /// function.
    pub unsafe fn extend_from_slice_unchecked(&mut self, slice: &[T])
    where
        T: Copy,
    {
        debug_assert!(slice.len() <= self.capacity() - self.len());

        // SAFETY: the caller reserved room for `slice.len()` more elements, so they fit between
        // `cur` and `end`, and `cur` stays in the allocation or one past its end. `slice` is
        // borrowed and this FastVec is borrowed mutably, so `slice` isn't in the FastVec's
        // allocation and the two ranges don't overlap. `T` is `Copy`, so its bytes are all there
        // is to copy.
        unsafe {
            ptr::copy_nonoverlapping(slice.as_ptr(), self.cur.as_ptr(), slice.len());
            self.cur = self.cur.add(slice.len());
        }
    }

    pub fn reserve(&mut self, additional: usize) {
        let Some(new_len) = self.len().checked_add(additional) else {
            capacity_overflow()
        };
        let capacity = self.capacity();
        if new_len > capacity {
            // The next power of two, so that there's room left after a reserve that is more than
            // double the capacity, and at least double (the capacity of a FastVec that was made
            // from a `Vec` may not be a power of two), so that a run of small reserves doesn't
            // reallocate every time. A length with no power of two above it is asked for as it
            // is, and is a capacity overflow in `layout`.
            let rounded = new_len.checked_next_power_of_two().unwrap_or(new_len);
            self.grow_to(rounded.max(capacity.saturating_mul(2)));
        }
    }

    /// Make a FastVec out of the parts of a `Vec<T, A>`.
    ///
    /// # Safety
    ///
    /// If `capacity` isn't 0, then `ptr` must be an allocation of `alloc` with
    /// the layout of `capacity` elements, whose first `len` elements are
    /// initialized, and the FastVec becomes the owner of both. If `capacity`
    /// is 0, then `len` must be 0 too.
    pub unsafe fn from_raw_parts_in(ptr: *mut T, len: usize, capacity: usize, alloc: A) -> Self {
        if capacity == 0 {
            // capacity 0 means the vec is probably a null pointer, create it ourselves
            return Self::with_capacity_in(0, alloc);
        }

        // network-safe: capacity > 0 (checked above), and a Vec with capacity has a non-null
        // pointer
        let ptr = NonNull::new(ptr).expect("null pointer");
        let cur = unsafe { ptr.add(len) };
        let end = unsafe { ptr.add(capacity) };
        Self {
            cur,
            end,
            ptr: ptr.cast(),
            alloc,
        }
    }
}

impl<T> FastVec<T, alloc::Global> {
    /// Create a new FastVec with the given capacity.
    ///
    /// Note that a capacity of 0 is not supported (as it would require an extra
    /// instruction that's usually unnecessary), and will be treated as 1.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_in(capacity, alloc::Global)
    }

    /// Make a FastVec out of the parts of a `Vec<T>`.
    ///
    /// # Safety
    ///
    /// The same as [`Self::from_raw_parts_in`], with the global allocator.
    pub unsafe fn from_raw_parts(ptr: *mut T, len: usize, capacity: usize) -> Self {
        unsafe { Self::from_raw_parts_in(ptr, len, capacity, alloc::Global) }
    }

    /// Turn this into a `Vec` without copying the elements.
    ///
    /// Only a FastVec of the global allocator can do this, because the `Vec`
    /// frees the allocation with the global allocator.
    pub fn into_vec(self) -> Vec<T> {
        // the Vec owns the allocation and the elements from here on
        let this = ManuallyDrop::new(self);
        // SAFETY: the allocation is from the global allocator with the layout of `capacity`
        // elements (the invariant of this type), and the first `len` elements are initialized
        unsafe { Vec::from_raw_parts(this.ptr.cast().as_ptr(), this.len(), this.capacity()) }
    }
}

const DEFAULT_CAPACITY: usize = 1;

impl<T> Default for FastVec<T> {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}
impl<T, A: Allocator> Drop for FastVec<T, A> {
    fn drop(&mut self) {
        let elements = ptr::slice_from_raw_parts_mut(self.ptr.cast::<T>().as_ptr(), self.len());
        // SAFETY: the first `len` elements are initialized, and nothing reads them after this.
        // self.ptr is an allocation of self.alloc with this layout (the invariant of this type).
        unsafe {
            ptr::drop_in_place(elements);
            self.alloc
                .deallocate(self.ptr, Self::layout(self.capacity()));
        };
    }
}

impl<T> From<Vec<T>> for FastVec<T> {
    fn from(vec: Vec<T>) -> Self {
        let mut fastvec = FastVec::with_capacity(vec.len());
        for element in vec {
            fastvec.push(element);
        }
        fastvec
    }
}
impl<T> From<FastVec<T>> for Vec<T> {
    fn from(fastvec: FastVec<T>) -> Self {
        fastvec.into_vec()
    }
}

pub struct FastVecFromVec<'orig, T> {
    fastvec: ManuallyDrop<FastVec<T>>,
    original: &'orig mut Vec<T>,
}

impl<'orig, T> FastVecFromVec<'orig, T> {
    pub fn new(data: &'orig mut Vec<T>) -> Self {
        Self {
            fastvec: ManuallyDrop::new(unsafe {
                FastVec::from_raw_parts(data.as_mut_ptr(), data.len(), data.capacity())
            }),
            original: data,
        }
    }
}
impl<T> Drop for FastVecFromVec<'_, T> {
    /// Move the FastVec contents back into the original Vec.
    fn drop(&mut self) {
        // we intentionally don't drop anything here
        unsafe {
            let new_vec = ManuallyDrop::take(&mut self.fastvec).into_vec();
            (self.original as *mut Vec<T>).write(new_vec);
        }
    }
}

impl<T> Deref for FastVecFromVec<'_, T> {
    type Target = FastVec<T>;

    fn deref(&self) -> &Self::Target {
        &self.fastvec
    }
}
impl<T> DerefMut for FastVecFromVec<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.fastvec
    }
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::{AllocError, Global},
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use super::*;

    /// An allocator that forwards to the global one and keeps track of what
    /// was asked of it.
    #[derive(Default)]
    struct Recorder {
        /// Every allocation that hasn't been freed, with its layout.
        live: RefCell<Vec<(NonNull<u8>, Layout)>>,
        allocations: Cell<usize>,
        grows: Cell<usize>,
    }
    impl Recorder {
        /// Stop tracking an allocation, which must have been made with this
        /// layout.
        fn forget(&self, ptr: NonNull<u8>, layout: Layout) {
            let mut live = self.live.borrow_mut();
            let index = live
                .iter()
                .position(|&live| live == (ptr, layout))
                .expect("freed or grew an allocation with a layout that it wasn't made with");
            live.swap_remove(index);
        }
    }
    unsafe impl Allocator for &Recorder {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let ptr = Global.allocate(layout)?;
            self.live.borrow_mut().push((ptr.cast(), layout));
            self.allocations.set(self.allocations.get() + 1);
            Ok(ptr)
        }
        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            self.forget(ptr, layout);
            unsafe { Global.deallocate(ptr, layout) }
        }
        unsafe fn grow(
            &self,
            ptr: NonNull<u8>,
            old_layout: Layout,
            new_layout: Layout,
        ) -> Result<NonNull<[u8]>, AllocError> {
            self.forget(ptr, old_layout);
            let new_ptr = unsafe { Global.grow(ptr, old_layout, new_layout) }?;
            self.live.borrow_mut().push((new_ptr.cast(), new_layout));
            self.grows.set(self.grows.get() + 1);
            Ok(new_ptr)
        }
    }

    /// Fill a FastVec past several reallocations and check the layouts that it
    /// asks its allocator for.
    fn check_layout_of<T: Copy + PartialEq + Debug>(value: impl Fn(usize) -> T) {
        let recorder = Recorder::default();
        let mut vec = FastVec::with_capacity_in(1, &recorder);
        for i in 0..100 {
            vec.push(value(i));
            assert_eq!(vec.as_ptr() as usize % mem::align_of::<T>(), 0);
        }
        assert_eq!(vec.len(), 100);
        for i in 0..100 {
            assert_eq!(*unsafe { vec.get_unchecked_mut(i) }, value(i));
        }

        assert_eq!(recorder.allocations.get(), 1);
        assert!(recorder.grows.get() > 0);
        let live = recorder.live.borrow().clone();
        let [(_, layout)] = live[..] else {
            panic!("expected one live allocation, not {live:?}");
        };
        assert_eq!(layout.align(), mem::align_of::<T>());
        assert_eq!(layout.size() % mem::size_of::<T>(), 0);
        assert!(layout.size() >= 100 * mem::size_of::<T>());

        // the Recorder panics if this frees with another layout than the one above
        drop(vec);
        assert!(recorder.live.borrow().is_empty());
    }

    #[test]
    fn layout_has_the_alignment_of_the_element() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        #[repr(align(64))]
        struct Overaligned(u8);

        check_layout_of(|i| i as u8);
        // a size that isn't a power of two isn't an alignment at all
        check_layout_of(|i| [i as u8; 3]);
        check_layout_of(|i| [i as u64; 3]);
        // a size that is a power of two, but not the alignment
        check_layout_of(|i| [i as u16; 4]);
        check_layout_of(|i| Overaligned(i as u8));
    }

    #[test]
    fn allocates_with_the_given_allocator() {
        let recorder = Recorder::default();
        let vec = FastVec::<u64, _>::with_capacity_in(16, &recorder);
        assert_eq!(recorder.allocations.get(), 1);
        assert_eq!(
            recorder.live.borrow()[0].1,
            Layout::array::<u64>(16).unwrap()
        );
        drop(vec);
        assert!(recorder.live.borrow().is_empty());
    }

    #[test]
    fn drop_drops_the_elements() {
        let counter = Rc::new(());
        let mut vec = FastVec::with_capacity(1);
        for _ in 0..10 {
            vec.push(Rc::clone(&counter));
        }
        assert_eq!(Rc::strong_count(&counter), 11);
        drop(vec);
        assert_eq!(Rc::strong_count(&counter), 1);

        // an empty one has nothing to drop
        drop(FastVec::<Rc<()>>::default());
    }

    #[test]
    fn into_vec_keeps_the_elements() {
        let counter = Rc::new(());
        let mut fastvec = FastVec::default();
        for _ in 0..10 {
            fastvec.push(Rc::clone(&counter));
        }
        let vec = fastvec.into_vec();
        assert_eq!(vec.len(), 10);
        assert_eq!(Rc::strong_count(&counter), 11);
        drop(vec);
        assert_eq!(Rc::strong_count(&counter), 1);

        let strings = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(Vec::from(FastVec::from(strings.clone())), strings);
    }

    #[test]
    fn reserve_grows_once() {
        let recorder = Recorder::default();
        let mut vec = FastVec::<u8, _>::with_capacity_in(1, &recorder);
        vec.reserve(1000);
        assert_eq!(recorder.grows.get(), 1);
        vec.extend_from_slice(&[7; 1000]);
        assert_eq!(recorder.grows.get(), 1);
        assert_eq!(vec.len(), 1000);

        // a reserve that already fits does nothing
        let mut vec = FastVec::<u8, _>::with_capacity_in(8, &recorder);
        vec.reserve(8);
        assert_eq!(recorder.grows.get(), 1);
        // and one that doesn't fit at least doubles the capacity
        vec.extend_from_slice(&[1; 8]);
        vec.reserve(1);
        vec.extend_from_slice(&[2; 8]);
        assert_eq!(recorder.grows.get(), 2);
    }

    #[test]
    fn reserve_rounds_up_to_a_power_of_two() {
        let mut vec = FastVec::<u8>::with_capacity(1);
        vec.reserve(5);
        assert_eq!(vec.capacity(), 8);
        vec.extend_from_slice(&[1; 5]);
        // what fits doesn't change the capacity
        vec.reserve(3);
        assert_eq!(vec.capacity(), 8);
        vec.reserve(4);
        assert_eq!(vec.capacity(), 16);
        // more than double: there's room left for what comes after it
        vec.reserve(1000);
        assert_eq!(vec.capacity(), 1024);
        vec.extend_from_slice(&[2; 1000]);
        vec.reserve(19);
        assert_eq!(vec.capacity(), 1024);
        // a length that is a power of two is kept
        let mut vec = FastVec::<u32>::with_capacity(1);
        vec.reserve(64);
        assert_eq!(vec.capacity(), 64);

        // a capacity that isn't a power of two (from a Vec) at least doubles
        let mut data = Vec::<u8>::with_capacity(24);
        data.extend_from_slice(&[3; 24]);
        let capacity = data.capacity();
        {
            let mut vec = FastVecFromVec::new(&mut data);
            vec.reserve(1);
            assert!(vec.capacity() >= 2 * capacity);
            assert!(vec.capacity() >= 32);
            vec.push(4);
        }
        assert_eq!(data.len(), 25);
        assert_eq!(data[..24], [3; 24]);
        assert_eq!(data[24], 4);
    }

    #[test]
    fn extend_from_slice_copies_the_elements() {
        fn check<T: Copy + PartialEq + Debug>(value: impl Fn(usize) -> T) {
            let elements = (0..300).map(&value).collect::<Vec<T>>();
            let mut vec = FastVec::<T>::with_capacity(1);
            vec.push(value(1000));
            // nothing, one element, up to the capacity exactly, and past it
            vec.extend_from_slice(&[]);
            vec.extend_from_slice(&elements[..1]);
            vec.reserve(62);
            assert_eq!(vec.capacity(), 64);
            vec.extend_from_slice(&elements[1..63]);
            assert_eq!(vec.len(), vec.capacity());
            vec.extend_from_slice(&[]);
            assert_eq!(vec.capacity(), 64);
            vec.extend_from_slice(&elements[63..]);
            vec.push(value(2000));

            let mut expected = vec![value(1000)];
            expected.extend_from_slice(&elements);
            expected.push(value(2000));
            assert_eq!(vec.into_vec(), expected);
        }

        check(|i| i as u8);
        check(|i| [i as u8; 3]);
        check(|i| i as u64 * 0x0101_0101_0101);
        check(|i| (i as u16, i as u64));
    }

    #[test]
    fn extend_from_slice_unchecked_fills_what_was_reserved() {
        let mut vec = FastVec::<u8>::with_capacity(4);
        // SAFETY: the capacity is 4
        unsafe {
            vec.extend_from_slice_unchecked(&[1, 2]);
            vec.extend_from_slice_unchecked(&[]);
            vec.push_unchecked(3);
            vec.extend_from_slice_unchecked(&[4]);
        }
        assert_eq!(vec.len(), 4);
        assert_eq!(vec.capacity(), 4);
        // the next element doesn't fit, so the elements move
        vec.push(5);
        assert_eq!(vec.into_vec(), [1, 2, 3, 4, 5]);
    }

    #[test]
    #[should_panic(expected = "capacity overflow")]
    fn reserve_checks_for_overflow() {
        let mut vec = FastVec::<u8>::with_capacity(1);
        vec.push(1);
        vec.reserve(usize::MAX);
    }

    #[test]
    #[should_panic(expected = "capacity overflow")]
    fn capacity_checks_for_overflow() {
        let _ = FastVec::<u64>::with_capacity(usize::MAX / 4);
    }

    #[test]
    fn from_vec_writes_back_to_the_vec() {
        // a Vec with no allocation
        let mut data = Vec::new();
        {
            let mut fastvec = FastVecFromVec::new(&mut data);
            for i in 0..100u8 {
                fastvec.push(i);
            }
        }
        assert_eq!(data, (0..100).collect::<Vec<u8>>());

        // and one that has elements already
        {
            let mut fastvec = FastVecFromVec::new(&mut data);
            fastvec.extend_from_slice(&[1; 1000]);
        }
        assert_eq!(data.len(), 1100);
        assert_eq!(data[..100], (0..100).collect::<Vec<u8>>());
        assert_eq!(data[100..], [1; 1000]);
    }
}
