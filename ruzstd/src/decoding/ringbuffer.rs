use crate::io::Read;
use alloc::alloc::{alloc, dealloc};
use core::{alloc::Layout, ptr::NonNull, slice};

pub struct RingBuffer {
    // Safety invariants:
    //
    // 1.
    //    a.`buf` must be a valid allocation of capacity `cap`
    //    b. ...unless `cap=0`, in which case it is dangling
    // 2. If tail≥head
    //    a. `head..tail` must contain initialized memory.
    //    b. Else, `head..` and `..tail` must be initialized
    // 3. `head` and `tail` are in bounds (≥ 0 and < cap)
    // 4. `tail` is never `cap` except for a full buffer, and instead uses the value `0`. In other words, `tail` always points to the place
    //    where the next element would go (if there is space)
    buf: NonNull<u8>,
    cap: usize,
    head: usize,
    tail: usize,
}

// SAFETY: RingBuffer does not hold any thread specific values -> it can be sent to another thread -> RingBuffer is Send
unsafe impl Send for RingBuffer {}

// SAFETY: Ringbuffer does not provide unsyncronized interior mutability which makes &RingBuffer Send -> RingBuffer is Sync
unsafe impl Sync for RingBuffer {}

impl RingBuffer {
    pub fn new() -> Self {
        RingBuffer {
            // SAFETY: Upholds invariant 1a as stated
            buf: NonNull::dangling(),
            cap: 0,
            // SAFETY: Upholds invariant 2-4
            head: 0,
            tail: 0,
        }
    }

    /// Return the number of bytes in the buffer.
    pub fn len(&self) -> usize {
        let (x, y) = self.data_slice_lengths();
        x + y
    }

    /// Return the amount of available space (in bytes) of the buffer.
    pub fn free(&self) -> usize {
        let (x, y) = self.free_slice_lengths();

        // We always keep one free slot as a sentinel
        (x + y).saturating_sub(1)
    }

    /// Empty the buffer and reset the head and tail.
    pub fn clear(&mut self) {
        // SAFETY: Upholds invariant 2, trivially
        // SAFETY: Upholds invariant 3; 0 is always valid
        self.head = 0;
        self.tail = 0;
    }

    /// Ensure that there's space for `amount` elements in the buffer.
    pub fn reserve(&mut self, amount: usize) {
        let free = self.free();
        if free >= amount {
            return;
        }

        self.reserve_amortized(amount - free);
    }

    #[inline(never)]
    #[cold]
    fn reserve_amortized(&mut self, amount: usize) {
        // SAFETY: if we were succesfully able to construct this layout when we allocated then it's also valid do so now
        let current_layout = unsafe { Layout::array::<u8>(self.cap).unwrap_unchecked() };

        // We always need at least 1 unused element as the sentinel, so add 1 to the required capacity
        let required = self.cap + amount;

        // We still grow exponentionally but only when the demand exceeds 2^k + 2 blocks
        // This is where the demand commonly settles when we have reached the window size (commonly a 2^k)
        // And the user code is regularly collecting chunks of decoded data
        const SLACK: usize = 2 * crate::common::MAX_BLOCK_SIZE as usize;
        let new_cap = if required <= SLACK {
            usize::max(self.cap.next_power_of_two(), required.next_power_of_two()) + 1
        } else {
            (required - SLACK).next_power_of_two() + SLACK + 1
        };

        vprintln!("Reallocate ringbuffer to fit: {} KB", new_cap / 1024);

        // Check that the capacity isn't bigger than isize::MAX, which is the max allowed by LLVM, or that
        // we are on a >= 64 bit system which will never allow that much memory to be allocated
        #[allow(clippy::assertions_on_constants)]
        {
            debug_assert!(usize::BITS >= 64 || new_cap < isize::MAX as usize);
        }

        let new_layout = Layout::array::<u8>(new_cap)
            .unwrap_or_else(|_| panic!("Could not create layout for u8 array of size {}", new_cap));

        // alloc the new memory region and panic if alloc fails
        // TODO maybe rework this to generate an error?
        let new_buf = unsafe {
            let new_buf = alloc(new_layout);

            NonNull::new(new_buf).expect("Allocating new space for the ringbuffer failed")
        };

        // If we had data before, copy it over to the newly alloced memory region
        if self.cap > 0 {
            let ((s1_ptr, s1_len), (s2_ptr, s2_len)) = self.data_slice_parts();

            unsafe {
                // SAFETY: Upholds invariant 2, we end up populating (0..(len₁ + len₂))
                new_buf.as_ptr().copy_from_nonoverlapping(s1_ptr, s1_len);
                new_buf
                    .as_ptr()
                    .add(s1_len)
                    .copy_from_nonoverlapping(s2_ptr, s2_len);
                dealloc(self.buf.as_ptr(), current_layout);
            }

            // SAFETY: Upholds invariant 3, head is 0 and in bounds, tail is only ever `cap` if the buffer
            // is entirely full
            self.tail = s1_len + s2_len;
            self.head = 0;
        }
        // SAFETY: Upholds invariant 1: the buffer was just allocated correctly
        self.buf = new_buf;
        self.cap = new_cap;
    }

    #[allow(dead_code)]
    pub fn push_back(&mut self, byte: u8) {
        self.reserve(1);

        // SAFETY: Upholds invariant 2 by writing initialized memory
        unsafe { self.buf.as_ptr().add(self.tail).write(byte) };
        // SAFETY: Upholds invariant 3 by wrapping `tail` around
        self.tail = (self.tail + 1) % self.cap;
    }

    /// Fetch the byte stored at the selected index from the buffer, returning it, or
    /// `None` if the index is out of bounds.
    #[allow(dead_code)]
    pub fn get(&self, idx: usize) -> Option<u8> {
        if idx < self.len() {
            // SAFETY: Establishes invariants on memory being initialized and the range being in-bounds
            // (Invariants 2 & 3)
            let idx = (self.head + idx) % self.cap;
            Some(unsafe { self.buf.as_ptr().add(idx).read() })
        } else {
            None
        }
    }
    /// Append the provided data to the end of `self`.
    pub fn extend(&mut self, data: &[u8]) {
        let len = data.len();
        let ptr = data.as_ptr();
        if len == 0 {
            return;
        }

        self.reserve(len);

        debug_assert!(self.len() + len < self.cap);
        debug_assert!(self.free() >= len, "free: {} len: {}", self.free(), len);

        let ((f1_ptr, f1_len), (f2_ptr, f2_len)) = self.free_slice_parts();
        debug_assert!(f1_len + f2_len >= len, "{} + {} < {}", f1_len, f2_len, len);

        let in_f1 = usize::min(len, f1_len);

        let in_f2 = len - in_f1;

        debug_assert!(in_f1 + in_f2 == len);

        unsafe {
            // SAFETY: `in_f₁ + in_f₂ = len`, so this writes `len` bytes total
            // upholding invariant 2
            if in_f1 > 0 {
                f1_ptr.copy_from_nonoverlapping(ptr, in_f1);
            }
            if in_f2 > 0 {
                f2_ptr.copy_from_nonoverlapping(ptr.add(in_f1), in_f2);
            }
        }
        // SAFETY: Upholds invariant 3 by wrapping `tail` around.
        self.tail = (self.tail + len) % self.cap;
    }

    /// Advance head past `amount` elements, effectively removing
    /// them from the buffer.
    pub fn drop_first_n(&mut self, amount: usize) {
        debug_assert!(amount <= self.len());
        let amount = usize::min(amount, self.len());
        // SAFETY: we maintain invariant 2 here since this will always lead to a smaller buffer
        // for amount≤len
        self.head = (self.head + amount) % self.cap;
    }

    /// Return the size of the two contiguous occupied sections of memory used
    /// by the buffer.
    // SAFETY: other code relies on this pointing to initialized halves of the buffer only
    fn data_slice_lengths(&self) -> (usize, usize) {
        // TODO can we do this branchless?
        let (len_after_head, len_to_tail) = if self.tail >= self.head {
            (self.tail - self.head, 0)
        } else {
            (self.cap - self.head, self.tail)
        };
        (len_after_head, len_to_tail)
    }

    // SAFETY: other code relies on this pointing to initialized halves of the buffer only
    /// Return pointers to the head and tail, and the length of each section.
    fn data_slice_parts(&self) -> ((*const u8, usize), (*const u8, usize)) {
        let (len_after_head, len_to_tail) = self.data_slice_lengths();

        (
            (unsafe { self.buf.as_ptr().add(self.head) }, len_after_head),
            (self.buf.as_ptr(), len_to_tail),
        )
    }

    /// Return references to each part of the ring buffer.
    pub fn as_slices(&self) -> (&[u8], &[u8]) {
        let (s1, s2) = self.data_slice_parts();
        unsafe {
            // SAFETY: relies on the behavior of data_slice_parts for producing initialized memory
            let s1 = slice::from_raw_parts(s1.0, s1.1);
            let s2 = slice::from_raw_parts(s2.0, s2.1);
            (s1, s2)
        }
    }

    // SAFETY: other code relies on this producing the lengths of free zones
    // at the beginning/end of the buffer. Everything else must be initialized
    /// Returns the size of the two unoccupied sections of memory used by the buffer.
    fn free_slice_lengths(&self) -> (usize, usize) {
        // TODO can we do this branchless?
        let (len_after_tail, len_to_head) = if self.tail < self.head {
            (self.head - self.tail, 0)
        } else {
            (self.cap - self.tail, self.head)
        };
        (len_to_head, len_after_tail)
    }

    /// Returns mutable references to the available space and the size of that available space,
    /// for the two sections in the buffer.
    // SAFETY: Other code relies on this pointing to the free zones, data after the first and before the second must
    // be valid
    fn free_slice_parts(&self) -> ((*mut u8, usize), (*mut u8, usize)) {
        let (len_to_head, len_after_tail) = self.free_slice_lengths();

        (
            (unsafe { self.buf.as_ptr().add(self.tail) }, len_after_tail),
            (self.buf.as_ptr(), len_to_head),
        )
    }

    /// Copies elements from the provided range to the end of the buffer.
    #[allow(dead_code)]
    pub fn extend_from_within(&mut self, start: usize, len: usize) {
        if start + len > self.len() {
            panic!(
                "Calls to this functions must respect start ({}) + len ({}) <= self.len() ({})!",
                start,
                len,
                self.len()
            );
        }

        self.reserve(len);

        // SAFETY: Requirements checked:
        // 1. explicitly checked above, resulting in a panic if it does not hold
        // 2. explicitly reserved enough memory
        unsafe { self.extend_from_within_unchecked(start, len) }
    }

    /// Copies data from the provided range to the end of the buffer, without
    /// first verifying that the unoccupied capacity is available.
    ///
    /// SAFETY:
    /// For this to be safe two requirements need to hold:
    /// 1. start + len <= self.len() so we do not copy uninitialised memory
    /// 2. More then len reserved space so we do not write out-of-bounds
    #[warn(unsafe_op_in_unsafe_fn)]
    pub unsafe fn extend_from_within_unchecked(&mut self, start: usize, len: usize) {
        debug_assert!(start + len <= self.len());
        debug_assert!(self.free() >= len);

        if self.head < self.tail {
            // Continuous source section and possibly non continuous write section:
            //
            //            H           T
            // Read:  ____XXXXSSSSXXXX________
            // Write: ________________DDDD____
            //
            // H: Head position (first readable byte)
            // T: Tail position (first writable byte)
            // X: Uninvolved bytes in the readable section
            // S: Source bytes, to be copied to D bytes
            // D: Destination bytes, going to be copied from S bytes
            // _: Uninvolved bytes in the writable section
            let after_tail = usize::min(len, self.cap - self.tail);

            let src = (
                // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                unsafe { self.buf.as_ptr().add(self.head + start) }.cast_const(),
                // Src length (see above diagram)
                self.tail - self.head - start,
            );

            let dst = (
                // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                unsafe { self.buf.as_ptr().add(self.tail) },
                // Dst length (see above diagram)
                self.cap - self.tail,
            );

            // SAFETY: `src` points at initialized data, `dst` points to writable memory
            // and does not overlap `src`.
            unsafe { copy_bytes_overshooting(src, dst, after_tail) }

            if after_tail < len {
                // The write section was not continuous:
                //
                //            H           T
                // Read:  ____XXXXSSSSXXXX__
                // Write: DD______________DD
                //
                // H: Head position (first readable byte)
                // T: Tail position (first writable byte)
                // X: Uninvolved bytes in the readable section
                // S: Source bytes, to be copied to D bytes
                // D: Destination bytes, going to be copied from S bytes
                // _: Uninvolved bytes in the writable section

                let src = (
                    // SAFETY: we are still within the memory range of `buf`
                    unsafe { src.0.add(after_tail) },
                    // Src length (see above diagram)
                    src.1 - after_tail,
                );
                let dst = (
                    self.buf.as_ptr(),
                    // Dst length overflowing (see above diagram)
                    self.head,
                );

                // SAFETY: `src` points at initialized data, `dst` points to writable memory
                // and does not overlap `src`.
                unsafe { copy_bytes_overshooting(src, dst, len - after_tail) }
            }
        } else {
            #[allow(clippy::collapsible_else_if)]
            if self.head + start > self.cap {
                // Continuous read section and destination section:
                //
                //                  T           H
                // Read:  XXSSSSXXXX____________XX
                // Write: __________DDDD__________
                //
                // H: Head position (first readable byte)
                // T: Tail position (first writable byte)
                // X: Uninvolved bytes in the readable section
                // S: Source bytes, to be copied to D bytes
                // D: Destination bytes, going to be copied from S bytes
                // _: Uninvolved bytes in the writable section

                let start = (self.head + start) % self.cap;

                let src = (
                    // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                    unsafe { self.buf.as_ptr().add(start) }.cast_const(),
                    // Src length (see above diagram)
                    self.tail - start,
                );

                let dst = (
                    // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                    unsafe { self.buf.as_ptr().add(self.tail) }, // Dst length (see above diagram)
                    // Dst length (see above diagram)
                    self.head - self.tail,
                );

                // SAFETY: `src` points at initialized data, `dst` points to writable memory
                // and does not overlap `src`.
                unsafe { copy_bytes_overshooting(src, dst, len) }
            } else {
                // Possibly non continuous read section and continuous destination section:
                //
                //            T           H
                // Read:  XXXX____________XXSSSSXX
                // Write: ____DDDD________________
                //
                // H: Head position (first readable byte)
                // T: Tail position (first writable byte)
                // X: Uninvolved bytes in the readable section
                // S: Source bytes, to be copied to D bytes
                // D: Destination bytes, going to be copied from S bytes
                // _: Uninvolved bytes in the writable section

                let after_start = usize::min(len, self.cap - self.head - start);

                let src = (
                    // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                    unsafe { self.buf.as_ptr().add(self.head + start) }.cast_const(),
                    // Src length - chunk 1 (see above diagram on the right)
                    self.cap - self.head - start,
                );

                let dst = (
                    // SAFETY: `len <= isize::MAX` and fits the memory range of `buf`
                    unsafe { self.buf.as_ptr().add(self.tail) },
                    // Dst length (see above diagram)
                    self.head - self.tail,
                );

                // SAFETY: `src` points at initialized data, `dst` points to writable memory
                // and does not overlap `src`.
                unsafe { copy_bytes_overshooting(src, dst, after_start) }

                if after_start < len {
                    // The read section was not continuous:
                    //
                    //                T           H
                    // Read:  SSXXXXXX____________XXSS
                    // Write: ________DDDD____________
                    //
                    // H: Head position (first readable byte)
                    // T: Tail position (first writable byte)
                    // X: Uninvolved bytes in the readable section
                    // S: Source bytes, to be copied to D bytes
                    // D: Destination bytes, going to be copied from S bytes
                    // _: Uninvolved bytes in the writable section

                    let src = (
                        self.buf.as_ptr().cast_const(),
                        // Src length - chunk 2 (see above diagram on the left)
                        self.tail,
                    );

                    let dst = (
                        // SAFETY: we are still within the memory range of `buf`
                        unsafe { dst.0.add(after_start) },
                        // Dst length (see above diagram)
                        dst.1 - after_start,
                    );

                    // SAFETY: `src` points at initialized data, `dst` points to writable memory
                    // and does not overlap `src`.
                    unsafe { copy_bytes_overshooting(src, dst, len - after_start) }
                }
            }
        }

        self.tail = (self.tail + len) % self.cap;
    }

    pub fn extend_and_fill(&mut self, fill_with: u8, fill_length: usize) {
        if fill_length == 0 {
            return;
        }
        self.reserve(fill_length);
        let ((ptr1, len1), (ptr2, len2)) = self.free_slice_parts();
        debug_assert!(len1 + len2 >= fill_length);
        let fill1 = usize::min(len1, fill_length);
        unsafe {
            ptr1.write_bytes(fill_with, fill1);
        }
        if fill1 < fill_length {
            let fill2 = fill_length - fill1;
            debug_assert_eq!(fill_length, fill1 + fill2);
            unsafe {
                ptr2.write_bytes(fill_with, fill2);
            }
        }
        self.tail = (self.tail + fill_length) % self.cap;
    }

    pub fn extend_from_reader<R: Read>(
        &mut self,
        mut read: R,
        fill_length: usize,
    ) -> Result<(), crate::io::Error> {
        if fill_length == 0 {
            return Ok(());
        }
        self.reserve(fill_length);
        let ((ptr1, len1), (ptr2, len2)) = self.free_slice_parts();
        debug_assert!(len1 + len2 >= fill_length);
        let fill1 = usize::min(len1, fill_length);
        let s1 = unsafe {
            ptr1.write_bytes(0, fill1);
            slice::from_raw_parts_mut(ptr1, fill1)
        };
        read.read_exact(s1)?;
        if fill1 < fill_length {
            let fill2 = fill_length - fill1;
            debug_assert_eq!(fill_length, fill1 + fill2);
            let s2 = unsafe {
                ptr2.write_bytes(0, fill2);
                slice::from_raw_parts_mut(ptr2, fill2)
            };
            read.read_exact(s2)?;
        }
        self.tail = (self.tail + fill_length) % self.cap;
        Ok(())
    }
}

impl Drop for RingBuffer {
    fn drop(&mut self) {
        if self.cap == 0 {
            return;
        }

        // SAFETY: is we were succesfully able to construct this layout when we allocated then it's also valid do so now
        // Relies on / establishes invariant 1
        let current_layout = unsafe { Layout::array::<u8>(self.cap).unwrap_unchecked() };

        unsafe {
            dealloc(self.buf.as_ptr(), current_layout);
        }
    }
}

/// Similar to ptr::copy_nonoverlapping
///
/// But it might overshoot the desired copy length if deemed useful
///
/// src and dst specify the entire length they are eligible for reading/writing respectively
/// in addition to the desired copy length.
///
/// This function will then copy in chunks and might copy up to chunk size - 1 more bytes from src to dst
/// if that operation does not read/write memory that does not belong to src/dst.
///
/// The chunk size is not part of the contract and may change depending on the target platform.
///
/// If that isn't possible we just fall back to ptr::copy_nonoverlapping
#[inline(always)]
unsafe fn copy_bytes_overshooting(
    src: (*const u8, usize),
    dst: (*mut u8, usize),
    copy_at_least: usize,
) {
    // By default use usize as the copy size
    #[cfg(all(not(target_feature = "sse2"), not(target_feature = "neon")))]
    type CopyType = usize;

    // Use u128 if we detect a simd feature
    #[cfg(target_feature = "neon")]
    type CopyType = u128;
    #[cfg(target_feature = "sse2")]
    type CopyType = u128;

    const COPY_AT_ONCE_SIZE: usize = core::mem::size_of::<CopyType>();
    let min_buffer_size = usize::min(src.1, dst.1);

    // Can copy in just one read+write, very common case
    if min_buffer_size >= COPY_AT_ONCE_SIZE && copy_at_least <= COPY_AT_ONCE_SIZE {
        dst.0
            .cast::<CopyType>()
            .write_unaligned(src.0.cast::<CopyType>().read_unaligned())
    } else {
        let copy_multiple = copy_at_least.next_multiple_of(COPY_AT_ONCE_SIZE);
        // Can copy in multiple simple instructions
        if min_buffer_size >= copy_multiple {
            let mut src_ptr = src.0.cast::<CopyType>();
            let src_ptr_end = src.0.add(copy_multiple).cast::<CopyType>();
            let mut dst_ptr = dst.0.cast::<CopyType>();

            while src_ptr < src_ptr_end {
                dst_ptr.write_unaligned(src_ptr.read_unaligned());
                src_ptr = src_ptr.add(1);
                dst_ptr = dst_ptr.add(1);
            }
        } else {
            // Fall back to standard memcopy
            dst.0.copy_from_nonoverlapping(src.0, copy_at_least);
        }
    }

    debug_assert_eq!(
        slice::from_raw_parts(src.0, copy_at_least),
        slice::from_raw_parts(dst.0, copy_at_least)
    );
}

#[cfg(test)]
mod tests {
    use super::RingBuffer;
    use alloc::vec::Vec;

    #[test]
    fn smoke() {
        let mut rb = RingBuffer::new();

        rb.reserve(15);
        assert_eq!(17, rb.cap);

        rb.extend(b"0123456789");
        assert_eq!(rb.len(), 10);
        assert_eq!(rb.as_slices().0, b"0123456789");
        assert_eq!(rb.as_slices().1, b"");

        rb.drop_first_n(5);
        assert_eq!(rb.len(), 5);
        assert_eq!(rb.as_slices().0, b"56789");
        assert_eq!(rb.as_slices().1, b"");

        rb.extend_from_within(2, 3);
        assert_eq!(rb.len(), 8);
        assert_eq!(rb.as_slices().0, b"56789789");
        assert_eq!(rb.as_slices().1, b"");

        rb.extend_from_within(0, 3);
        assert_eq!(rb.len(), 11);
        assert_eq!(rb.as_slices().0, b"56789789567");
        assert_eq!(rb.as_slices().1, b"");

        rb.extend_from_within(0, 2);
        assert_eq!(rb.len(), 13);
        assert_eq!(rb.as_slices().0, b"567897895675");
        assert_eq!(rb.as_slices().1, b"6");

        rb.drop_first_n(11);
        assert_eq!(rb.len(), 2);
        assert_eq!(rb.as_slices().0, b"5");
        assert_eq!(rb.as_slices().1, b"6");

        rb.extend(b"0123456789");
        assert_eq!(rb.len(), 12);
        assert_eq!(rb.as_slices().0, b"5");
        assert_eq!(rb.as_slices().1, b"60123456789");

        rb.drop_first_n(11);
        assert_eq!(rb.len(), 1);
        assert_eq!(rb.as_slices().0, b"9");
        assert_eq!(rb.as_slices().1, b"");

        rb.extend(b"0123456789");
        assert_eq!(rb.len(), 11);
        assert_eq!(rb.as_slices().0, b"9012345");
        assert_eq!(rb.as_slices().1, b"6789");
    }

    #[test]
    fn edge_cases() {
        // Fill exactly, then empty then fill again
        let mut rb = RingBuffer::new();
        rb.reserve(16);
        assert_eq!(17, rb.cap);
        rb.extend(b"0123456789012345");
        assert_eq!(17, rb.cap);
        assert_eq!(16, rb.len());
        assert_eq!(0, rb.free());
        rb.drop_first_n(16);
        assert_eq!(0, rb.len());
        assert_eq!(16, rb.free());
        rb.extend(b"0123456789012345");
        assert_eq!(16, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!(17, rb.cap);
        assert_eq!(1, rb.as_slices().0.len());
        assert_eq!(15, rb.as_slices().1.len());

        rb.clear();

        // data in both slices and then reserve
        rb.extend(b"0123456789012345");
        rb.drop_first_n(8);
        rb.extend(b"67890123");
        assert_eq!(16, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!(17, rb.cap);
        assert_eq!(9, rb.as_slices().0.len());
        assert_eq!(7, rb.as_slices().1.len());
        rb.reserve(1);
        assert_eq!(16, rb.len());
        assert_eq!(16, rb.free());
        assert_eq!(33, rb.cap);
        assert_eq!(16, rb.as_slices().0.len());
        assert_eq!(0, rb.as_slices().1.len());

        rb.clear();

        // fill exactly, then extend from within
        rb.extend(b"0123456789012345");
        rb.extend_from_within(0, 16);
        assert_eq!(32, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!(33, rb.cap);
        assert_eq!(32, rb.as_slices().0.len());
        assert_eq!(0, rb.as_slices().1.len());

        // extend from within cases
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        rb.extend(b"01234567");
        rb.drop_first_n(5);
        rb.extend_from_within(0, 3);
        assert_eq!(4, rb.as_slices().0.len());
        assert_eq!(2, rb.as_slices().1.len());

        rb.drop_first_n(2);
        assert_eq!(2, rb.as_slices().0.len());
        assert_eq!(2, rb.as_slices().1.len());
        rb.extend_from_within(0, 4);
        assert_eq!(2, rb.as_slices().0.len());
        assert_eq!(6, rb.as_slices().1.len());

        rb.drop_first_n(2);
        assert_eq!(6, rb.as_slices().0.len());
        assert_eq!(0, rb.as_slices().1.len());
        rb.drop_first_n(2);
        assert_eq!(4, rb.as_slices().0.len());
        assert_eq!(0, rb.as_slices().1.len());
        rb.extend_from_within(0, 4);
        assert_eq!(7, rb.as_slices().0.len());
        assert_eq!(1, rb.as_slices().1.len());

        let mut rb = RingBuffer::new();
        rb.reserve(8);
        rb.extend(b"11111111");
        rb.drop_first_n(7);
        rb.extend(b"111");
        assert_eq!(2, rb.as_slices().0.len());
        assert_eq!(2, rb.as_slices().1.len());
        rb.extend_from_within(0, 4);
        assert_eq!(b"11", rb.as_slices().0);
        assert_eq!(b"111111", rb.as_slices().1);
    }

    /// `push_back` and `get` against a plain `Vec` that does the same thing.
    ///
    /// Both were `#[allow(dead_code)]` with no caller anywhere in the crate, so neither had ever
    /// run. They are kept rather than deleted because `get` answers `None` outside the readable
    /// range - a contract a caller depends on, not a copy of another function.
    ///
    /// Written against a model instead of `cap`/`tail`: the ring grows its capacity on demand and
    /// keeps one slot as a sentinel, so an assertion on the internal indices would encode today's
    /// growth policy rather than the behaviour. The loop is long enough to wrap the buffer
    /// several times over, which is the case that matters.
    #[test]
    fn push_back_and_get_match_a_plain_vec_across_wraps() {
        let mut rb = RingBuffer::new();
        rb.reserve(4);
        let mut model: Vec<u8> = Vec::new();

        for i in 0..200u32 {
            let byte = (i % 251) as u8;
            rb.push_back(byte);
            model.push(byte);
            assert_eq!(model.len(), rb.len(), "длина после push_back {i}");

            // Every readable index still holds what the model says, and one past the end is
            // `None` rather than a byte from the free region or a panic.
            for (idx, want) in model.iter().enumerate() {
                assert_eq!(Some(*want), rb.get(idx), "get({idx}) после push_back {i}");
            }
            assert_eq!(None, rb.get(model.len()), "get(len) должен быть None");
            assert_eq!(
                None,
                rb.get(usize::MAX - 1),
                "get(далеко за концом) должен быть None"
            );
        }
    }

    /// `extend` with an empty slice must not touch capacity or length.
    ///
    /// The early return exists because `reserve(0)` followed by a null source pointer would
    /// still go through the copy arithmetic; the corpus never passes an empty slice, so the
    /// branch had never run.
    #[test]
    fn extending_with_an_empty_slice_changes_nothing() {
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        let cap = rb.cap;
        rb.extend(b"abc");
        rb.extend(b"");

        assert_eq!(3, rb.len());
        assert_eq!(cap, rb.cap, "пустой extend не должен перевыделять буфер");
        assert_eq!(b"abc", rb.as_slices().0);
    }

    /// The guard in `extend_from_within` is the only thing keeping the unsafe callee honest.
    ///
    /// Without it the copy reads past the readable range, so the panic is part of the contract
    /// and not an accident.
    #[test]
    #[should_panic(expected = "must respect start")]
    fn extend_from_within_rejects_a_range_past_the_end() {
        let mut rb = RingBuffer::new();
        rb.reserve(16);
        rb.extend(b"0123456789");
        // 8 + 4 = 12 > len 10: one byte short of the bound.
        rb.extend_from_within(8, 4);
    }

    /// `extend_from_reader` splits the destination when the free region wraps.
    ///
    /// The single-copy branch runs for every decode corpus file; the split one only when the
    /// ring has already wrapped, which is why it sat at 0% while the crate was at 91%.
    #[test]
    fn extend_from_reader_fills_across_the_wrap() {
        let mut rb = RingBuffer::new();
        rb.reserve(15);
        assert_eq!(17, rb.cap);
        rb.extend(b"0123456789");
        // head = 2, tail = 10. Nine bytes lie free before `head`, but one slot is the sentinel,
        // so eight are usable - and only seven of those sit before the end of the buffer.
        rb.drop_first_n(2);
        assert_eq!(8, rb.free());

        let mut src: &[u8] = b"abcdefgh";
        rb.extend_from_reader(&mut src, 8)
            .expect("reader has 8 bytes");

        assert_eq!(16, rb.len());
        // Seven bytes land before the end of the buffer, the eighth wraps to the start.
        assert_eq!(b"23456789abcdefg", rb.as_slices().0);
        assert_eq!(b"h", rb.as_slices().1);
        assert_eq!(Some(b'h'), rb.get(15));

        // A reader too short for the request is an error, not a short fill that still claims the
        // bytes: the length must stay where the last successful read left it.
        let mut short: &[u8] = b"xy";
        let err = rb.extend_from_reader(&mut short, 5);
        assert!(
            err.is_err(),
            "нехватка байт у читателя обязана быть ошибкой"
        );
        assert_eq!(16, rb.len(), "неудачное чтение не должно удлинять буфер");
    }

    /// Exact growth policy of `reserve` at the small boundary and at the block-slack boundary.
    ///
    /// `reserve` passes `amount - free` to `reserve_amortized`, not `amount + free`; the latter
    /// only differs when some space is already free, so that case gets its own state. The two
    /// branches of the amortised sizing meet at `SLACK = 2 * MAX_BLOCK_SIZE = 262144`: one byte
    /// below, equal and one/two bytes above pin both the `required <= SLACK` test and every
    /// arithmetic term around it. Capacities are golden because the formula is the contract the
    /// allocation and wrap invariants rest on.
    #[test]
    fn reserve_golden_capacities_at_small_and_slack_boundaries() {
        let cases: &[(usize, usize)] = &[
            (0, 0),
            (1, 2),
            (15, 17),
            (16, 17),
            (17, 33),
            (262_143, 262_145),
            (262_144, 262_145),
            (262_145, 262_146),
            (262_146, 262_147),
        ];
        for &(amount, want_cap) in cases {
            let mut rb = RingBuffer::new();
            rb.reserve(amount);
            assert_eq!(want_cap, rb.cap, "reserve({amount}) на пустом буфере");
            assert_eq!(0, rb.len(), "reserve({amount}) не должен менять длину");
            let want_free = if want_cap == 0 { 0 } else { want_cap - 1 };
            assert_eq!(
                want_free,
                rb.free(),
                "reserve({amount}) обязан дать sentinel"
            );
        }

        // Some space is already free: reserve(14) needs 4 more, not 14 + 10 = 24 more.
        let mut rb = RingBuffer::new();
        rb.reserve(15);
        assert_eq!(17, rb.cap);
        rb.extend(b"012345");
        assert_eq!(6, rb.len());
        assert_eq!(10, rb.free());
        rb.reserve(10);
        assert_eq!(17, rb.cap, "ровно свободное место не требует роста");
        rb.reserve(11);
        assert_eq!(33, rb.cap, "нехватка 1 байта растёт до 33, а не до 65");
        assert_eq!(6, rb.len());
        assert_eq!(b"012345", rb.as_slices().0);

        // The same non-zero-free path across the slack branch: cap 262145, free 262144,
        // reserve(262145) asks for one more byte, so required = cap + 1 = 262146 > SLACK.
        let mut rb = RingBuffer::new();
        rb.reserve(262_144);
        assert_eq!(262_145, rb.cap);
        assert_eq!(262_144, rb.free());
        rb.reserve(262_145);
        assert_eq!(262_147, rb.cap);
        assert_eq!(0, rb.len());
    }

    /// `extend` golden state on an empty buffer, at the last free slot, and across a wrap.
    ///
    /// The empty slice is a no-op before capacity is touched. A non-empty slice on a zero-capacity
    /// ring allocates 5 bytes for 3 bytes of data (round up to 4 plus sentinel), an exact fit
    /// does not reallocate, and the tail arithmetic is checked where it wraps to 0 and where the
    /// ring ends up split into two non-empty sections.
    #[test]
    fn extend_golden_states_across_boundaries_and_wraps() {
        let mut rb = RingBuffer::new();
        rb.extend(b"");
        assert_eq!(0, rb.cap, "пустой extend на новом буфере не аллоцирует");
        assert_eq!(0, rb.len());

        rb.extend(b"abc");
        assert_eq!(5, rb.cap);
        assert_eq!(3, rb.len());
        assert_eq!(1, rb.free());
        assert_eq!((&b"abc"[..], &b""[..]), rb.as_slices());

        // Exactly the last free slot: no growth, tail lands at 4.
        rb.extend(b"d");
        assert_eq!(5, rb.cap);
        assert_eq!(4, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!((&b"abcd"[..], &b""[..]), rb.as_slices());

        // One more byte reallocates to 9 and keeps the data contiguous.
        rb.extend(b"e");
        assert_eq!(9, rb.cap);
        assert_eq!(5, rb.len());
        assert_eq!(3, rb.free());
        assert_eq!((&b"abcde"[..], &b""[..]), rb.as_slices());

        // A wrap over the end with (tail + len) > cap, so both `%` and `/` differ.
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        assert_eq!(9, rb.cap);
        rb.extend(b"abcde");
        rb.drop_first_n(2);
        assert_eq!(3, rb.len());
        assert_eq!(5, rb.free());
        rb.extend(b"wxyz");
        assert_eq!(9, rb.cap);
        assert_eq!(7, rb.len());
        assert_eq!(1, rb.free());
        assert_eq!((&b"cdewxyz"[..], &b""[..]), rb.as_slices());
        assert_eq!(Some(b'c'), rb.get(0));
        assert_eq!(Some(b'z'), rb.get(6));
        assert_eq!(None, rb.get(7));

        // A split result with both occupied sections non-empty: 13 bytes + 2 bytes = 15, which
        // also differs from the product 26.
        let mut rb = RingBuffer::new();
        rb.reserve(16);
        assert_eq!(17, rb.cap);
        rb.extend(b"0123456789");
        rb.drop_first_n(4);
        assert_eq!(6, rb.len());
        assert_eq!(10, rb.free());
        rb.extend(b"ABCDEFGHI");
        assert_eq!(17, rb.cap);
        assert_eq!(15, rb.len());
        assert_eq!(1, rb.free());
        assert_eq!((&b"456789ABCDEFG"[..], &b"HI"[..]), rb.as_slices());
        let expected = b"456789ABCDEFGHI";
        for (idx, &byte) in expected.iter().enumerate() {
            assert_eq!(Some(byte), rb.get(idx), "get({idx})");
        }
        assert_eq!(None, rb.get(15));
    }

    /// `extend_and_fill` golden state: empty fill, exact fit, growth, and a fill split by the wrap.
    #[test]
    fn extend_and_fill_golden_states_and_wrap_split() {
        let mut rb = RingBuffer::new();
        rb.extend_and_fill(0x11, 0);
        assert_eq!(0, rb.cap);
        assert_eq!(0, rb.len());

        rb.extend_and_fill(0x11, 5);
        assert_eq!(9, rb.cap);
        assert_eq!(5, rb.len());
        assert_eq!(3, rb.free());
        assert_eq!((&[0x11; 5][..], &b""[..]), rb.as_slices());

        // Fill the remaining three free slots exactly, then one more triggers growth.
        rb.extend_and_fill(0x22, 3);
        assert_eq!(9, rb.cap);
        assert_eq!(8, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!(
            (
                &[0x11, 0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x22][..],
                &b""[..]
            ),
            rb.as_slices()
        );

        rb.extend_and_fill(0x33, 1);
        assert_eq!(17, rb.cap);
        assert_eq!(9, rb.len());
        assert_eq!(7, rb.free());
        assert_eq!(
            (
                &[0x11, 0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x22, 0x33][..],
                &b""[..]
            ),
            rb.as_slices()
        );

        // The free region wraps: four bytes at the end of the allocation, one at the start.
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        assert_eq!(9, rb.cap);
        rb.extend(b"abcde");
        rb.drop_first_n(2);
        assert_eq!(5, rb.free());
        rb.extend_and_fill(0xAB, 5);
        assert_eq!(9, rb.cap);
        assert_eq!(8, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!((&b"cde\xAB\xAB\xAB\xAB"[..], &b"\xAB"[..]), rb.as_slices());
        let expected = b"cde\xAB\xAB\xAB\xAB\xAB";
        for (idx, &byte) in expected.iter().enumerate() {
            assert_eq!(Some(byte), rb.get(idx), "get({idx})");
        }
    }

    /// `extend_from_reader` golden state and the exact number of `read_exact` calls.
    ///
    /// When the destination does not wrap, the whole fill is one `read_exact`; entering the
    /// second-write branch at equality would call the reader again with an empty buffer, which a
    /// custom `read_exact` observer sees even though the default implementation makes it a no-op.
    #[test]
    fn extend_from_reader_golden_states_and_call_shape() {
        struct RecordingReader {
            data: alloc::vec::Vec<u8>,
            pos: usize,
            exact_calls: usize,
            exact_lens: alloc::vec::Vec<usize>,
        }

        impl RecordingReader {
            fn new(data: &[u8]) -> Self {
                Self {
                    data: data.to_vec(),
                    pos: 0,
                    exact_calls: 0,
                    exact_lens: alloc::vec::Vec::new(),
                }
            }
        }

        impl crate::io::Read for RecordingReader {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
                let count = (self.data.len() - self.pos).min(buf.len());
                buf[..count].copy_from_slice(&self.data[self.pos..self.pos + count]);
                self.pos += count;
                Ok(count)
            }

            fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), crate::io::Error> {
                self.exact_calls += 1;
                self.exact_lens.push(buf.len());
                if buf.len() > self.data.len() - self.pos {
                    return Err(crate::io::Error::from(crate::io::ErrorKind::UnexpectedEof));
                }
                buf.copy_from_slice(&self.data[self.pos..self.pos + buf.len()]);
                self.pos += buf.len();
                Ok(())
            }
        }

        // Zero length never reaches the reader and never allocates.
        let mut rb = RingBuffer::new();
        let mut reader = RecordingReader::new(b"");
        rb.extend_from_reader(&mut reader, 0)
            .expect("нулевое чтение успешно");
        assert_eq!(0, rb.cap);
        assert_eq!(0, rb.len());
        assert_eq!(0, reader.exact_calls);

        // A contiguous destination uses exactly one read_exact of the full length.
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        assert_eq!(9, rb.cap);
        let mut reader = RecordingReader::new(b"abcdefgh");
        rb.extend_from_reader(&mut reader, 5)
            .expect("пять байт читаются");
        assert_eq!(
            1, reader.exact_calls,
            "без переноса чтение должно быть одно"
        );
        assert_eq!(&[5][..], &reader.exact_lens[..]);
        assert_eq!(5, rb.len());
        assert_eq!(3, rb.free());
        assert_eq!((&b"abcde"[..], &b""[..]), rb.as_slices());

        // A split destination reads 7 bytes before the end and 2 after the wrap.
        let mut rb = RingBuffer::new();
        rb.reserve(16);
        assert_eq!(17, rb.cap);
        rb.extend(b"0123456789");
        rb.drop_first_n(4);
        assert_eq!(10, rb.free());
        let mut reader = RecordingReader::new(b"123456789");
        rb.extend_from_reader(&mut reader, 9)
            .expect("девять байт через перенос");
        assert_eq!(2, reader.exact_calls);
        assert_eq!(&[7, 2][..], &reader.exact_lens[..]);
        assert_eq!(15, rb.len());
        assert_eq!(1, rb.free());
        assert_eq!((&b"4567891234567"[..], &b"89"[..]), rb.as_slices());
        assert_eq!(Some(b'4'), rb.get(0));
        assert_eq!(Some(b'9'), rb.get(14));
        assert_eq!(None, rb.get(15));
    }

    /// A short reader fails without claiming the bytes and leaves the ring usable.
    #[test]
    fn extend_from_reader_short_reader_does_not_advance_tail() {
        let mut rb = RingBuffer::new();
        rb.reserve(8);
        rb.extend(b"abc");
        let mut short: &[u8] = b"xy";
        assert!(rb.extend_from_reader(&mut short, 5).is_err());
        assert_eq!(3, rb.len());
        assert_eq!((&b"abc"[..], &b""[..]), rb.as_slices());
        // The next read still lands after the existing three bytes.
        let mut ok: &[u8] = b"defg";
        rb.extend_from_reader(&mut ok, 4)
            .expect("чтение после ошибки");
        assert_eq!(7, rb.len());
        assert_eq!((&b"abcdefg"[..], &b""[..]), rb.as_slices());
    }

    /// `len` and `as_slices` are golden in every layout, including both halves of a wrap.
    ///
    /// `data_slice_lengths` is the single source for both, so the four return values a mutation
    /// substitutes are checked on an empty, contiguous, offset and wrapped buffer; the wrapped
    /// case has lengths 13 and 2, which distinguishes the sum from the product too.
    #[test]
    fn length_and_slice_layouts_are_golden() {
        let rb = RingBuffer::new();
        assert_eq!(0, rb.len());
        assert_eq!(0, rb.free());
        assert_eq!((&b""[..], &b""[..]), rb.as_slices());

        let mut rb = RingBuffer::new();
        rb.reserve(15);
        assert_eq!(17, rb.cap);
        rb.extend(b"0123456789");
        assert_eq!(10, rb.len());
        assert_eq!((&b"0123456789"[..], &b""[..]), rb.as_slices());
        rb.drop_first_n(4);
        assert_eq!(6, rb.len());
        assert_eq!((&b"456789"[..], &b""[..]), rb.as_slices());

        let mut rb = RingBuffer::new();
        rb.reserve(16);
        rb.extend(b"0123456789");
        rb.drop_first_n(4);
        rb.extend(b"ABCDEFGHI");
        assert_eq!(15, rb.len());
        assert_eq!((&b"456789ABCDEFG"[..], &b"HI"[..]), rb.as_slices());
        assert_eq!(Some(b'H'), rb.get(13));
        assert_eq!(Some(b'I'), rb.get(14));
        assert_eq!(None, rb.get(15));
    }

    /// Drop must return the allocation; a `Drop::drop` turned into `()` leaks it.
    ///
    /// The test binary installs a thread-local counting allocator around `System`; running the
    /// test body on one thread keeps other tests' allocations out of the delta. `reserve` grows
    /// twice, so the old buffer is freed by `reserve_amortized` and only the final buffer is left
    /// for `Drop`.
    #[cfg(feature = "std")]
    #[test]
    fn drop_releases_the_ringbuffer_allocation() {
        extern crate std;
        use core::cell::Cell;
        use std::alloc::{GlobalAlloc, Layout, System};

        struct Probe;
        std::thread_local! {
            static LIVE: Cell<isize> = const { Cell::new(0) };
        }
        unsafe impl GlobalAlloc for Probe {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let ptr = System.alloc(layout);
                if !ptr.is_null() {
                    LIVE.with(|live| live.set(live.get() + layout.size() as isize));
                }
                ptr
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                LIVE.with(|live| live.set(live.get() - layout.size() as isize));
                System.dealloc(ptr, layout);
            }
            unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
                let ptr = System.alloc_zeroed(layout);
                if !ptr.is_null() {
                    LIVE.with(|live| live.set(live.get() + layout.size() as isize));
                }
                ptr
            }
            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
                let new_ptr = System.realloc(ptr, layout, new_size);
                if !new_ptr.is_null() {
                    LIVE.with(|live| {
                        live.set(live.get() - layout.size() as isize + new_size as isize)
                    });
                }
                new_ptr
            }
        }
        #[global_allocator]
        static ALLOCATOR: Probe = Probe;

        let before = LIVE.with(|live| live.get());
        {
            let mut rb = RingBuffer::new();
            rb.reserve(15);
            assert_eq!(17, rb.cap);
            rb.extend(b"abc");
            rb.reserve(64);
            assert_eq!(129, rb.cap);
            assert_eq!(3, rb.len());
        }
        assert_eq!(
            before,
            LIVE.with(|live| live.get()),
            "Drop обязан освободить буфер (иначе утечка)"
        );
    }

    /// `extend_from_within` copies a range of already-written bytes onto the tail, including the
    /// case where the copy wraps around the end of the buffer. It delegates to an unchecked
    /// routine with two branches - continuous write section and wrapped one - and both were
    /// reachable only through paths no test took, so twelve mutations of the offset arithmetic
    /// survived.
    ///
    /// The check is a comparison against a plain `Vec` over every legal (start, len) pair for two
    /// capacities and both head/tail orders. A wrong branch or an off-by-one in the wrap shows up
    /// as a difference in the bytes, not as a crash, which is exactly why it survived.
    #[test]
    fn extend_from_within_agrees_with_a_vec_for_every_range() {
        // Second family: a tail that sits next to the end of the buffer, with the head still at
        // zero, so the copy has to wrap its destination. `copy_bytes_overshooting` is asked for
        // `after_tail` bytes first and the rest on the wrap, and the split only differs from a
        // single copy when the tail is close to the capacity.
        for cap in [8usize, 17] {
            for near_end in [1usize, 2, 3] {
                let mut rb = RingBuffer::new();
                rb.reserve(cap);
                let written = cap - near_end;
                for i in 0..written {
                    rb.push_back((i as u8).wrapping_mul(11));
                }
                let expect: alloc::vec::Vec<u8> =
                    (0..written).map(|i| (i as u8).wrapping_mul(11)).collect();
                assert_eq!(expect.len(), rb.len());

                for start in 0..=expect.len() {
                    for len in 0..=(expect.len() - start).min(rb.free()) {
                        let mut copy = RingBuffer::new();
                        copy.reserve(cap);
                        for i in 0..written {
                            copy.push_back((i as u8).wrapping_mul(11));
                        }
                        let mut want = expect.clone();
                        copy.extend_from_within(start, len);
                        want.extend_from_slice(&expect[start..start + len]);
                        let mut got: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                        for i in 0..copy.len() {
                            got.push(copy.get(i).expect("байт по индексу"));
                        }
                        assert_eq!(
                            want, got,
                            "хвост у конца: cap={} near_end={} start={} len={}",
                            cap, near_end, start, len
                        );
                    }
                }
            }
        }

        for cap in [8usize, 17] {
            for read in 0..cap {
                for extra in [0usize, 1, 3] {
                    // Full buffer, then drop `read` bytes: head moves forward, tail stays behind.
                    // A fresh buffer per (start, len) pair: `RingBuffer` is not `Clone`, and the
                    // layout is part of what is under test, so it is rebuilt the same way.
                    let fill = |read: usize, extra: usize| {
                        let mut rb = RingBuffer::new();
                        rb.reserve(cap);
                        for i in 0..cap {
                            rb.push_back((i as u8).wrapping_mul(7));
                        }
                        rb.drop_first_n(read);
                        for k in 0..extra {
                            rb.push_back(200u8.wrapping_add(k as u8));
                        }
                        rb
                    };

                    let mut expect: alloc::vec::Vec<u8> =
                        (0..cap).map(|i| (i as u8).wrapping_mul(7)).collect();
                    expect.drain(..read);
                    for k in 0..extra {
                        expect.push(200u8.wrapping_add(k as u8));
                    }
                    let rb = fill(read, extra);

                    assert_eq!(
                        expect.len(),
                        rb.len(),
                        "раскладка cap={} read={} extra={}",
                        cap,
                        read,
                        extra
                    );

                    for start in 0..=expect.len() {
                        for len in 0..=(expect.len() - start).min(rb.free()) {
                            let mut copy = fill(read, extra);
                            let mut want = expect.clone();
                            copy.extend_from_within(start, len);
                            want.extend_from_slice(&expect[start..start + len]);

                            let mut got: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                            for i in 0..copy.len() {
                                got.push(copy.get(i).expect("байт по индексу"));
                            }
                            assert_eq!(
                                want, got,
                                "cap={} read={} extra={} start={} len={}",
                                cap, read, extra, start, len
                            );
                        }
                    }
                }
            }
        }
    }
}
