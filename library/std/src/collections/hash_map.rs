//! SwissTable storage with keyed default hashing, as in hashbrown.
//!
//! A table of `buckets` slots (a power of two, at least 4) is one allocation:
//! the `(K, V)` slots, then `buckets + GROUP` control bytes. A full slot's
//! control byte holds the top seven bits of its hash; the others are `EMPTY`
//! or `DELETED`. Lookups compare eight control bytes at a time as a `u64`.
//! The last `GROUP` control bytes repeat the first ones, so a group read at
//! any slot stays in the allocation and sees the slots it wraps around to.
use crate::alloc_crate::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use crate::alloc_crate::collections::TryReserveError;
use crate::alloc_crate::vec::Vec;
pub use crate::hash::{DefaultHasher, RandomState};
use core::borrow::Borrow;
use core::hash::{BuildHasher, Hash};
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::mem::{self, MaybeUninit};
use core::ops::Index;
use core::ptr::{self, NonNull};

/// Control bytes compared at once.
const GROUP: usize = 8;
const EMPTY: u8 = 0xFF;
const DELETED: u8 = 0x80;
const LOW_BITS: u64 = 0x0101_0101_0101_0101;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;

/// The control byte of a full slot: the top seven bits of its hash.
#[inline]
fn tag(hash: u64) -> u8 {
    (hash >> 57) as u8
}

#[inline]
fn is_full(ctrl: u8) -> bool {
    ctrl & 0x80 == 0
}

/// The high bit of each byte of `group` that equals `tag`. A byte just above
/// a match can also be reported; it then holds `tag ^ 1`, so its slot is
/// full and the key comparison rejects it.
#[inline]
fn match_tag(group: u64, tag: u8) -> u64 {
    let x = group ^ (LOW_BITS * tag as u64);
    x.wrapping_sub(LOW_BITS) & !x & HIGH_BITS
}

#[inline]
fn match_empty(group: u64) -> u64 {
    group & (group << 1) & HIGH_BITS
}

#[inline]
fn match_empty_or_deleted(group: u64) -> u64 {
    group & HIGH_BITS
}

#[inline]
fn match_full(group: u64) -> u64 {
    !group & HIGH_BITS
}

/// The position in its group of the first byte a match mask reports.
#[inline]
fn lowest(mask: u64) -> usize {
    mask.trailing_zeros() as usize / 8
}

/// The control bytes of slots `pos..pos + GROUP`.
///
/// # Safety
///
/// `ctrl` points to an allocated table's control bytes and `pos < buckets`.
#[inline]
unsafe fn load_group(ctrl: *const u8, pos: usize) -> u64 {
    // SAFETY: the table has `buckets + GROUP` control bytes.
    unsafe { u64::from_le(ptr::read_unaligned(ctrl.add(pos).cast::<u64>())) }
}

/// Slot `index` of the table whose control bytes start at `ctrl`. Slots are
/// stored in reverse just below the control bytes.
///
/// # Safety
///
/// The table is allocated and `index < buckets`.
#[inline]
unsafe fn slot_at<K, V>(ctrl: *mut u8, index: usize) -> *mut (K, V) {
    // SAFETY: the slots fill the `buckets` positions below the control bytes.
    unsafe { ctrl.cast::<(K, V)>().sub(index + 1) }
}

/// The slot count for `capacity` entries, as hashbrown picks it with 8-byte
/// groups: at least one empty slot in small tables, 1/8 empty otherwise.
fn capacity_to_buckets(capacity: usize, slot_size: usize) -> Option<usize> {
    if capacity < 15 {
        let capacity = capacity.max(if slot_size <= 1 { 7 } else { 3 });
        return Some(if capacity < 4 {
            4
        } else if capacity < 8 {
            8
        } else {
            16
        });
    }
    Some((capacity.checked_mul(8)? / 7).next_power_of_two())
}

fn bucket_mask_to_capacity(bucket_mask: usize) -> usize {
    if bucket_mask < 8 {
        bucket_mask
    } else {
        (bucket_mask + 1) / 8 * 7
    }
}

#[derive(Clone, Copy)]
enum Fallibility {
    Fallible,
    Infallible,
}

impl Fallibility {
    fn capacity_overflow(self) -> TryReserveError {
        match self {
            // Obtain the standard capacity error without alloc's private constructors.
            Fallibility::Fallible => Vec::<u8>::new().try_reserve(usize::MAX).unwrap_err(),
            Fallibility::Infallible => panic!("Hash table capacity overflow"),
        }
    }
    fn alloc_err(self, layout: Layout) -> TryReserveError {
        match self {
            // Repeat the failed request through Vec to obtain its allocation
            // error, whose layout has alignment 1. If the retry succeeds,
            // report a capacity overflow instead.
            Fallibility::Fallible => Vec::<u8>::new()
                .try_reserve_exact(layout.size())
                .err()
                .unwrap_or_else(|| Fallibility::Fallible.capacity_overflow()),
            Fallibility::Infallible => handle_alloc_error(layout),
        }
    }
}

/// The size and alignment of a table's `(K, V)` slots. The code that
/// allocates, resizes and rehashes tables takes it instead of `K` and `V`,
/// so it is compiled once rather than for every entry type.
#[derive(Clone, Copy)]
struct SlotLayout {
    size: usize,
    align: usize,
}

impl SlotLayout {
    fn of<T>() -> Self {
        Self {
            size: mem::size_of::<T>(),
            align: mem::align_of::<T>(),
        }
    }

    /// The allocation for `buckets` slots and the offset of its control bytes.
    fn table(self, buckets: usize) -> Option<(Layout, usize)> {
        let offset = self.size.checked_mul(buckets)?;
        let size = offset.checked_add(buckets)?.checked_add(GROUP)?;
        Some((Layout::from_size_align(size, self.align).ok()?, offset))
    }
}

/// Hashes the key in slot `index` of the table whose control bytes start at
/// the pointer. It is only called for slots that hold an entry.
type SlotHasher<'a> = &'a dyn Fn(*mut u8, usize) -> u64;

/// Drops the entry at a slot, or `None` if entries need no dropping.
type SlotDrop = Option<unsafe fn(*mut u8)>;

/// # Safety
///
/// `slot` points to an initialized `T` that is not used again.
unsafe fn drop_slot<T>(slot: *mut u8) {
    // SAFETY: guaranteed by the caller.
    unsafe { ptr::drop_in_place(slot.cast::<T>()) }
}

/// Copies a slot of `size` bytes. Slots of up to eight words are copied a
/// word at a time, which is faster than calling `memcpy` for each one.
///
/// # Safety
///
/// Both slots span `size` bytes and do not overlap.
#[inline]
unsafe fn copy_slot(from: *const u8, to: *mut u8, size: usize) {
    if size.is_multiple_of(8) && size <= 64 {
        let mut offset = 0;
        while offset < size {
            // SAFETY: the word lies inside both slots. `MaybeUninit` keeps
            // padding bytes uninitialized rather than reading them as integers.
            unsafe {
                let word = ptr::read_unaligned(from.add(offset).cast::<MaybeUninit<u64>>());
                ptr::write_unaligned(to.add(offset).cast::<MaybeUninit<u64>>(), word);
            }
            offset += 8;
        }
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { ptr::copy_nonoverlapping(from, to, size) };
    }
}

/// A table's control bytes and counts, without its entry type. Without an
/// allocation, `bucket_mask` is 0 and `ctrl` dangles; `items` is then 0,
/// and lookups check it first.
struct RawTableInner {
    ctrl: NonNull<u8>,
    bucket_mask: usize,
    /// Entries that can still go into `EMPTY` slots before a resize.
    growth_left: usize,
    items: usize,
}

impl RawTableInner {
    const fn new() -> Self {
        Self {
            ctrl: NonNull::dangling(),
            bucket_mask: 0,
            growth_left: 0,
            items: 0,
        }
    }

    /// An empty table with `buckets` slots, a power of two of at least 4.
    fn allocate(
        slot: SlotLayout,
        buckets: usize,
        fallibility: Fallibility,
    ) -> Result<Self, TryReserveError> {
        let Some((layout, offset)) = slot.table(buckets) else {
            return Err(fallibility.capacity_overflow());
        };
        // SAFETY: the layout holds at least `GROUP` control bytes, so it is not empty.
        let base = unsafe { alloc(layout) };
        if base.is_null() {
            return Err(fallibility.alloc_err(layout));
        }
        // SAFETY: the control bytes start `offset` bytes into the allocation
        // and fill the rest of it.
        let ctrl = unsafe {
            let ctrl = base.add(offset);
            ptr::write_bytes(ctrl, EMPTY, buckets + GROUP);
            NonNull::new_unchecked(ctrl)
        };
        Ok(Self {
            ctrl,
            bucket_mask: buckets - 1,
            growth_left: bucket_mask_to_capacity(buckets - 1),
            items: 0,
        })
    }

    fn with_capacity(
        slot: SlotLayout,
        capacity: usize,
        fallibility: Fallibility,
    ) -> Result<Self, TryReserveError> {
        if capacity == 0 {
            return Ok(Self::new());
        }
        match capacity_to_buckets(capacity, slot.size) {
            Some(buckets) => Self::allocate(slot, buckets, fallibility),
            None => Err(fallibility.capacity_overflow()),
        }
    }

    /// Frees the allocation without dropping entries.
    fn free_buckets(&mut self, slot: SlotLayout) {
        if self.bucket_mask == 0 {
            return;
        }
        if let Some((layout, offset)) = slot.table(self.buckets()) {
            // SAFETY: `allocate` made this allocation with the same layout.
            unsafe { dealloc(self.ctrl.as_ptr().sub(offset), layout) };
        }
        *self = Self::new();
    }

    fn buckets(&self) -> usize {
        self.bucket_mask + 1
    }

    /// The control byte of slot `index`, which is below `buckets() + GROUP`.
    #[inline]
    fn ctrl(&self, index: usize) -> u8 {
        // SAFETY: allocated tables have `buckets() + GROUP` control bytes.
        unsafe { *self.ctrl.as_ptr().add(index) }
    }

    /// The control bytes of slots `pos..pos + GROUP`, for `pos < buckets()`
    /// of an allocated table.
    #[inline]
    fn group(&self, pos: usize) -> u64 {
        // SAFETY: allocated tables have `buckets() + GROUP` control bytes.
        unsafe { load_group(self.ctrl.as_ptr(), pos) }
    }

    /// Sets the control byte of slot `index` and its copy past the end.
    #[inline]
    fn set_ctrl(&mut self, index: usize, ctrl: u8) {
        // Slots below GROUP repeat at `buckets() + index`. In a table smaller
        // than a group, they repeat at `GROUP + index` instead, after the
        // EMPTY bytes that pad the first group.
        let mirror = (index.wrapping_sub(GROUP) & self.bucket_mask) + GROUP;
        // SAFETY: both positions are below `buckets() + GROUP` for an index
        // below `buckets()`.
        unsafe {
            *self.ctrl.as_ptr().add(index) = ctrl;
            *self.ctrl.as_ptr().add(mirror) = ctrl;
        }
    }

    /// Slot `index` of an allocated table, `index < buckets()`, as bytes.
    #[inline]
    fn slot_bytes(&self, index: usize, size: usize) -> *mut u8 {
        // SAFETY: the slots fill the `buckets()` positions below the control bytes.
        unsafe { self.ctrl.as_ptr().sub((index + 1) * size) }
    }

    /// The first `EMPTY` or `DELETED` slot of the probe sequence for `hash`.
    /// The table must have one.
    #[inline]
    fn find_insert_slot(&self, hash: u64) -> usize {
        let ctrl = self.ctrl.as_ptr();
        let mask = self.bucket_mask;
        let mut pos = hash as usize & mask;
        let mut stride = 0;
        loop {
            // SAFETY: the table is allocated and `pos` is below `buckets()`.
            let vacant = match_empty_or_deleted(unsafe { load_group(ctrl, pos) });
            if vacant != 0 {
                return self.fix_insert_slot((pos + lowest(vacant)) & mask);
            }
            stride += GROUP;
            pos = (pos + stride) & mask;
        }
    }

    /// In a table smaller than a group, a match on the padding after the last
    /// slot wraps to a slot that may be full; take the first vacant one instead.
    #[inline]
    fn fix_insert_slot(&self, index: usize) -> usize {
        if is_full(self.ctrl(index)) {
            lowest(match_empty_or_deleted(self.group(0)))
        } else {
            index
        }
    }

    /// Marks full slot `index` vacant; the caller takes its entry.
    fn erase(&mut self, index: usize) {
        // If no group-wide run of non-EMPTY slots covers this slot, no probe
        // ever went past it, so it can become EMPTY rather than DELETED.
        let before = index.wrapping_sub(GROUP) & self.bucket_mask;
        let empty_before = match_empty(self.group(before));
        let empty_after = match_empty(self.group(index));
        let run = empty_before.leading_zeros() / 8 + empty_after.trailing_zeros() / 8;
        let ctrl = if run as usize >= GROUP {
            DELETED
        } else {
            self.growth_left += 1;
            EMPTY
        };
        self.set_ctrl(index, ctrl);
        self.items -= 1;
    }

    fn iter(&self) -> RawIter {
        RawIter::new(self.ctrl, self.items)
    }

    /// Marks every slot `EMPTY` without dropping entries.
    fn clear_no_drop(&mut self) {
        if self.bucket_mask != 0 {
            // SAFETY: allocated tables have `buckets() + GROUP` control bytes.
            unsafe { ptr::write_bytes(self.ctrl.as_ptr(), EMPTY, self.buckets() + GROUP) };
        }
        self.items = 0;
        self.growth_left = bucket_mask_to_capacity(self.bucket_mask);
    }

    /// Makes room for `additional` more entries, rehashing in place or
    /// moving to a larger allocation.
    #[cold]
    #[inline(never)]
    fn reserve_rehash(
        &mut self,
        slot: SlotLayout,
        additional: usize,
        hasher: SlotHasher<'_>,
        drop: SlotDrop,
        fallibility: Fallibility,
    ) -> Result<(), TryReserveError> {
        let Some(needed) = self.items.checked_add(additional) else {
            return Err(fallibility.capacity_overflow());
        };
        let full_capacity = bucket_mask_to_capacity(self.bucket_mask);
        if needed <= full_capacity / 2 {
            // Plenty of the capacity is held by DELETED slots.
            self.rehash_in_place(slot, hasher, drop);
            Ok(())
        } else {
            self.resize(slot, needed.max(full_capacity + 1), hasher, fallibility)
        }
    }

    /// Moves every entry into a new allocation for at least `capacity`
    /// entries. If `hasher` unwinds, the table is unchanged.
    fn resize(
        &mut self,
        slot: SlotLayout,
        capacity: usize,
        hasher: SlotHasher<'_>,
        fallibility: Fallibility,
    ) -> Result<(), TryReserveError> {
        let Some(buckets) = capacity_to_buckets(capacity, slot.size) else {
            return Err(fallibility.capacity_overflow());
        };
        let mut next = Unfilled {
            table: Self::allocate(slot, buckets, fallibility)?,
            slot,
        };
        let mut iter = self.iter();
        while let Some(index) = iter.next() {
            let hash = hasher(self.ctrl.as_ptr(), index);
            let target = next.table.find_insert_slot(hash);
            next.table.set_ctrl(target, tag(hash));
            // SAFETY: the entry moves to a vacant slot of the new table; the
            // old allocation is freed below without dropping it.
            unsafe {
                copy_slot(
                    self.slot_bytes(index, slot.size),
                    next.table.slot_bytes(target, slot.size),
                    slot.size,
                )
            };
        }
        let mut table = mem::replace(&mut next.table, Self::new());
        table.items = self.items;
        table.growth_left -= self.items;
        mem::replace(self, table).free_buckets(slot);
        Ok(())
    }

    /// Clears the DELETED slots by moving entries within the allocation.
    fn rehash_in_place(&mut self, slot: SlotLayout, hasher: SlotHasher<'_>, drop: SlotDrop) {
        // Mark full slots DELETED and the others EMPTY: DELETED now means
        // "not yet rehashed".
        let mut pos = 0;
        while pos < self.buckets() {
            let full = match_full(self.group(pos));
            let converted = (!full).wrapping_add(full >> 7);
            // SAFETY: allocated tables have `buckets() + GROUP` control bytes.
            unsafe {
                ptr::write_unaligned(
                    self.ctrl.as_ptr().add(pos).cast::<u64>(),
                    u64::to_le(converted),
                )
            };
            pos += GROUP;
        }
        let tail = if self.buckets() < GROUP {
            self.buckets()
        } else {
            GROUP
        };
        let copy_to = if self.buckets() < GROUP {
            GROUP
        } else {
            self.buckets()
        };
        // SAFETY: the copy goes from the first slots to their mirror bytes,
        // which do not overlap them.
        unsafe {
            ptr::copy_nonoverlapping(self.ctrl.as_ptr(), self.ctrl.as_ptr().add(copy_to), tail)
        };

        let guard = Rehashing {
            table: self,
            slot,
            drop,
        };
        let table = &mut *guard.table;
        let mask = table.bucket_mask;
        for index in 0..table.buckets() {
            if table.ctrl(index) != DELETED {
                continue;
            }
            loop {
                let hash = hasher(table.ctrl.as_ptr(), index);
                let next = table.find_insert_slot(hash);
                let probe = hash as usize & mask;
                // Within the same probe group the move gains nothing.
                if (index.wrapping_sub(probe) & mask) / GROUP
                    == (next.wrapping_sub(probe) & mask) / GROUP
                {
                    table.set_ctrl(index, tag(hash));
                    break;
                }
                let previous = table.ctrl(next);
                table.set_ctrl(next, tag(hash));
                let from = table.slot_bytes(index, slot.size);
                let to = table.slot_bytes(next, slot.size);
                if previous == EMPTY {
                    table.set_ctrl(index, EMPTY);
                    // SAFETY: the entry moves to an EMPTY slot.
                    unsafe { copy_slot(from, to, slot.size) };
                    break;
                }
                // The target holds an entry not yet rehashed: swap it here
                // and place it next.
                // SAFETY: both slots hold entries and are distinct.
                unsafe { ptr::swap_nonoverlapping(from, to, slot.size) };
            }
        }
    }

    /// Shrinks the allocation to fit at least `min_size` entries.
    fn shrink_to(&mut self, slot: SlotLayout, min_size: usize, hasher: SlotHasher<'_>) {
        let min_size = self.items.max(min_size);
        if min_size == 0 {
            self.free_buckets(slot);
            return;
        }
        let Some(buckets) = capacity_to_buckets(min_size, slot.size) else {
            return;
        };
        if buckets < self.buckets() {
            // Infallible: the allocations panic or abort instead of failing.
            if self.items == 0 {
                if let Ok(table) = Self::allocate(slot, buckets, Fallibility::Infallible) {
                    mem::replace(self, table).free_buckets(slot);
                }
            } else {
                let _ = self.resize(slot, min_size, hasher, Fallibility::Infallible);
            }
        }
    }
}

/// A table being filled by `resize`; if the hasher unwinds, it is freed
/// while the old table keeps the entries.
struct Unfilled {
    table: RawTableInner,
    slot: SlotLayout,
}
impl Drop for Unfilled {
    fn drop(&mut self) {
        self.table.free_buckets(self.slot);
    }
}

/// Drops the entries a panicking hasher left unplaced during an in-place
/// rehash, and recounts the growth left.
struct Rehashing<'a> {
    table: &'a mut RawTableInner,
    slot: SlotLayout,
    drop: SlotDrop,
}
impl Drop for Rehashing<'_> {
    fn drop(&mut self) {
        let table = &mut *self.table;
        for index in 0..table.buckets() {
            if table.ctrl(index) == DELETED {
                table.set_ctrl(index, EMPTY);
                if let Some(drop) = self.drop {
                    // SAFETY: DELETED slots still hold entries during a rehash.
                    unsafe { drop(table.slot_bytes(index, self.slot.size)) };
                }
                table.items -= 1;
            }
        }
        table.growth_left = bucket_mask_to_capacity(table.bucket_mask) - table.items;
    }
}

/// Leaves the table empty however dropping its entries ends.
struct Clearing<'a>(&'a mut RawTableInner);
impl Drop for Clearing<'_> {
    fn drop(&mut self) {
        self.0.clear_no_drop();
    }
}

/// A table of `(K, V)` entries: lookups and entry access, typed.
struct RawTable<K, V> {
    inner: RawTableInner,
    marker: PhantomData<(K, V)>,
}

// SAFETY: the table owns its entries like a `Vec<(K, V)>` does.
unsafe impl<K: Send, V: Send> Send for RawTable<K, V> {}
// SAFETY: shared access only reads entries, as through `&Vec<(K, V)>`.
unsafe impl<K: Sync, V: Sync> Sync for RawTable<K, V> {}

impl<K, V> RawTable<K, V> {
    const fn new() -> Self {
        Self {
            inner: RawTableInner::new(),
            marker: PhantomData,
        }
    }

    fn slot_layout() -> SlotLayout {
        SlotLayout::of::<(K, V)>()
    }

    fn slot_drop() -> SlotDrop {
        if mem::needs_drop::<(K, V)>() {
            Some(drop_slot::<(K, V)>)
        } else {
            None
        }
    }

    fn with_capacity(capacity: usize, fallibility: Fallibility) -> Result<Self, TryReserveError> {
        Ok(Self {
            inner: RawTableInner::with_capacity(Self::slot_layout(), capacity, fallibility)?,
            marker: PhantomData,
        })
    }

    fn len(&self) -> usize {
        self.inner.items
    }

    fn capacity(&self) -> usize {
        self.inner.items + self.inner.growth_left
    }

    /// Slot `index` of an allocated table, `index < buckets()`.
    #[inline]
    fn slot(&self, index: usize) -> *mut (K, V) {
        // SAFETY: the slots fill the `buckets()` positions below the control bytes.
        unsafe { slot_at(self.inner.ctrl.as_ptr(), index) }
    }

    /// The entry in full slot `index`.
    #[inline]
    fn entry(&self, index: usize) -> (&K, &V) {
        // SAFETY: full slots hold initialized entries the table owns.
        let (key, value) = unsafe { &*self.slot(index) };
        (key, value)
    }

    /// The entry in full slot `index`, with its value mutable.
    #[inline]
    fn entry_mut(&mut self, index: usize) -> (&K, &mut V) {
        // SAFETY: full slots hold initialized entries the table owns.
        let (key, value) = unsafe { &mut *self.slot(index) };
        (key, value)
    }

    /// The full slot holding `key` in an allocated table.
    #[inline]
    fn find<Q: ?Sized + Eq>(&self, hash: u64, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        // Locals, so the probe loop keeps them in registers.
        let ctrl = self.inner.ctrl.as_ptr();
        let mask = self.inner.bucket_mask;
        let tag = tag(hash);
        let mut pos = hash as usize & mask;
        let mut stride = 0;
        loop {
            // SAFETY: the table is allocated and `pos` is below `buckets()`.
            let group = unsafe { load_group(ctrl, pos) };
            let mut matches = match_tag(group, tag);
            while matches != 0 {
                let index = (pos + lowest(matches)) & mask;
                // SAFETY: a matching tag marks a full slot.
                let stored = unsafe { &(*slot_at::<K, V>(ctrl, index)).0 };
                if stored.borrow() == key {
                    return Some(index);
                }
                matches &= matches - 1;
            }
            if match_empty(group) != 0 {
                return None;
            }
            stride += GROUP;
            pos = (pos + stride) & mask;
        }
    }

    /// The full slot holding `key`, or else the first `EMPTY` or `DELETED`
    /// slot of its probe sequence. The table must have growth left.
    #[inline]
    fn find_or_insert_slot(&self, hash: u64, key: &K) -> Result<usize, usize>
    where
        K: Eq,
    {
        let ctrl = self.inner.ctrl.as_ptr();
        let mask = self.inner.bucket_mask;
        let tag = tag(hash);
        let mut pos = hash as usize & mask;
        let mut stride = 0;
        let mut insert = None;
        loop {
            // SAFETY: the table is allocated and `pos` is below `buckets()`.
            let group = unsafe { load_group(ctrl, pos) };
            let mut matches = match_tag(group, tag);
            while matches != 0 {
                let index = (pos + lowest(matches)) & mask;
                // SAFETY: a matching tag marks a full slot.
                if unsafe { &(*slot_at::<K, V>(ctrl, index)).0 } == key {
                    return Ok(index);
                }
                matches &= matches - 1;
            }
            if insert.is_none() {
                let vacant = match_empty_or_deleted(group);
                if vacant != 0 {
                    insert = Some((pos + lowest(vacant)) & mask);
                }
            }
            if let Some(index) = insert
                && match_empty(group) != 0
            {
                return Err(self.inner.fix_insert_slot(index));
            }
            stride += GROUP;
            pos = (pos + stride) & mask;
        }
    }

    /// Fills vacant slot `index`, returning it.
    #[inline]
    fn insert_in_slot(&mut self, hash: u64, index: usize, key: K, value: V) -> usize {
        // EMPTY is 0xFF and DELETED 0x80: only filling an EMPTY slot uses growth.
        self.inner.growth_left -= (self.inner.ctrl(index) & 1) as usize;
        self.inner.set_ctrl(index, tag(hash));
        // SAFETY: the slot is vacant and in bounds.
        unsafe { ptr::write(self.slot(index), (key, value)) };
        self.inner.items += 1;
        index
    }

    /// Removes the entry in full slot `index`.
    fn erase(&mut self, index: usize) -> (K, V) {
        self.inner.erase(index);
        // SAFETY: the slot was full; its control byte no longer claims it.
        unsafe { ptr::read(self.slot(index)) }
    }

    /// Takes the entry out of full slot `index` and marks it `EMPTY`, for
    /// tables that are emptied as a whole and never probed meanwhile.
    fn take(&mut self, index: usize) -> (K, V) {
        self.inner.set_ctrl(index, EMPTY);
        self.inner.items -= 1;
        // SAFETY: the slot was full; its control byte no longer claims it.
        unsafe { ptr::read(self.slot(index)) }
    }

    fn iter(&self) -> RawIter {
        self.inner.iter()
    }

    /// Drops every entry. If a destructor unwinds, the table is still left
    /// empty and the entries after that one are leaked, as in rustc.
    fn clear(&mut self) {
        if self.inner.items == 0 {
            return;
        }
        let clearing = Clearing(&mut self.inner);
        Self::drop_entries(clearing.0);
    }

    fn drop_entries(table: &RawTableInner) {
        if mem::needs_drop::<(K, V)>() {
            let mut iter = table.iter();
            while let Some(index) = iter.next() {
                // SAFETY: the iterator yields each full slot once.
                unsafe { ptr::drop_in_place(slot_at::<K, V>(table.ctrl.as_ptr(), index)) };
            }
        }
    }

    fn reserve_rehash(
        &mut self,
        additional: usize,
        hasher: SlotHasher<'_>,
        fallibility: Fallibility,
    ) -> Result<(), TryReserveError> {
        let (slot, drop) = (Self::slot_layout(), Self::slot_drop());
        self.inner
            .reserve_rehash(slot, additional, hasher, drop, fallibility)
    }

    fn drop_table(&mut self) {
        if self.inner.items != 0 {
            Self::drop_entries(&self.inner);
        }
        self.inner.free_buckets(Self::slot_layout());
    }
}

// The destructor only drops the entries and frees memory, so borrowed data in
// them may already be dead, as for `Vec`.
#[cfg(not(test))]
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for RawTable<K, V> {
    fn drop(&mut self) {
        self.drop_table();
    }
}
// Stable rustc compiles this module for `crates/flux-cli/tests/hash_collections.rs`
// and rejects `may_dangle`.
#[cfg(test)]
impl<K, V> Drop for RawTable<K, V> {
    fn drop(&mut self) {
        self.drop_table();
    }
}

impl<K: Clone, V: Clone> Clone for RawTable<K, V> {
    fn clone(&self) -> Self {
        if self.inner.bucket_mask == 0 {
            return Self::new();
        }
        // Infallible: the allocation panics or aborts instead of failing.
        let Ok(inner) = RawTableInner::allocate(
            Self::slot_layout(),
            self.inner.buckets(),
            Fallibility::Infallible,
        ) else {
            return Self::new();
        };
        let mut next = Self {
            inner,
            marker: PhantomData,
        };
        // Each clone is counted as it lands, so a panicking clone drops only those.
        let mut iter = self.iter();
        while let Some(index) = iter.next() {
            let (key, value) = self.entry(index);
            let entry = (key.clone(), value.clone());
            // SAFETY: the slot is vacant in the new table.
            unsafe { ptr::write(next.slot(index), entry) };
            next.inner.set_ctrl(index, self.inner.ctrl(index));
            next.inner.items += 1;
        }
        // SAFETY: both tables have `buckets() + GROUP` control bytes; this
        // also copies the DELETED bytes, keeping the same capacity.
        unsafe {
            ptr::copy_nonoverlapping(
                self.inner.ctrl.as_ptr(),
                next.inner.ctrl.as_ptr(),
                self.inner.buckets() + GROUP,
            )
        };
        next.inner.growth_left = self.inner.growth_left;
        next
    }
}

/// The indices of a table's full slots, a group of control bytes at a time.
/// Slots already yielded may be emptied meanwhile; the table must not move
/// entries or reallocate.
#[derive(Clone, Copy)]
struct RawIter {
    ctrl: NonNull<u8>,
    /// The first slot of the current group.
    base: usize,
    /// Full slots of the current group not yet yielded.
    full: u64,
    remaining: usize,
}

// SAFETY: a RawIter only reads control bytes; the iterators holding it carry
// the table's ownership in their own types.
unsafe impl Send for RawIter {}
// SAFETY: as above.
unsafe impl Sync for RawIter {}

impl RawIter {
    fn new(ctrl: NonNull<u8>, items: usize) -> Self {
        let full = if items == 0 {
            0
        } else {
            // SAFETY: a table with entries has at least `GROUP` control bytes.
            match_full(unsafe { load_group(ctrl.as_ptr(), 0) })
        };
        Self {
            ctrl,
            base: 0,
            full,
            remaining: items,
        }
    }

    const fn empty() -> Self {
        Self {
            ctrl: NonNull::dangling(),
            base: 0,
            full: 0,
            remaining: 0,
        }
    }

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.remaining == 0 {
            return None;
        }
        while self.full == 0 {
            self.base += GROUP;
            // SAFETY: a full slot remains at or after `base`, so the group
            // starts below `buckets()`.
            self.full = match_full(unsafe { load_group(self.ctrl.as_ptr(), self.base) });
        }
        let index = self.base + lowest(self.full);
        self.full &= self.full - 1;
        self.remaining -= 1;
        Some(index)
    }

    /// Slot `index` of the table this iterates.
    #[inline]
    fn slot<K, V>(&self, index: usize) -> *mut (K, V) {
        // SAFETY: the index came from this iterator, so it is a slot of the table.
        unsafe { slot_at(self.ctrl.as_ptr(), index) }
    }
}

pub struct HashMap<K, V, S = crate::hash::RandomState> {
    hash_builder: S,
    table: RawTable<K, V>,
}

impl<K: Clone, V: Clone, S: Clone> Clone for HashMap<K, V, S> {
    fn clone(&self) -> Self {
        Self {
            hash_builder: self.hash_builder.clone(),
            table: self.table.clone(),
        }
    }
}

impl<K, V> HashMap<K, V, crate::hash::RandomState> {
    pub fn new() -> Self {
        Self::with_hasher(crate::hash::RandomState::new())
    }
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_hasher(capacity, crate::hash::RandomState::new())
    }
}

impl<K, V, S> HashMap<K, V, S> {
    pub fn with_capacity_and_hasher(capacity: usize, hash_builder: S) -> Self {
        // Infallible: the allocation panics or aborts instead of failing.
        let table = RawTable::with_capacity(capacity, Fallibility::Infallible)
            .unwrap_or_else(|_| RawTable::new());
        Self {
            hash_builder,
            table,
        }
    }
    pub const fn with_hasher(hash_builder: S) -> Self {
        Self {
            hash_builder,
            table: RawTable::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.table.len()
    }
    pub fn is_empty(&self) -> bool {
        self.table.len() == 0
    }
    pub fn capacity(&self) -> usize {
        self.table.capacity()
    }
    pub fn hasher(&self) -> &S {
        &self.hash_builder
    }
    pub fn clear(&mut self) {
        self.table.clear();
    }
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter {
            raw: self.table.iter(),
            marker: PhantomData,
        }
    }
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut {
            raw: self.table.iter(),
            marker: PhantomData,
        }
    }
    pub fn keys(&self) -> Keys<'_, K, V> {
        Keys { inner: self.iter() }
    }
    pub fn values(&self) -> Values<'_, K, V> {
        Values { inner: self.iter() }
    }
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut {
            inner: self.iter_mut(),
        }
    }
    pub fn into_keys(self) -> IntoKeys<K, V> {
        IntoKeys {
            inner: self.into_iter(),
        }
    }
    pub fn into_values(self) -> IntoValues<K, V> {
        IntoValues {
            inner: self.into_iter(),
        }
    }
    /// Removes every entry, keeping the capacity, and yields them.
    pub fn drain(&mut self) -> Drain<'_, K, V> {
        // The map holds no table meanwhile, so that it stays valid if the
        // drain is leaked.
        let table = mem::replace(&mut self.table, RawTable::new());
        Drain {
            raw: table.iter(),
            table,
            home: &mut self.table,
        }
    }
    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut keep: F) {
        self.extract_if(|key, value| !keep(key, value))
            .for_each(drop);
    }
    /// Lazily removes entries accepted by the predicate.
    pub fn extract_if<F>(&mut self, pred: F) -> ExtractIf<'_, K, V, F>
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        ExtractIf {
            state: self.extract_state(),
            pred,
        }
    }
    pub(super) fn extract_state(&mut self) -> ExtractState<'_, K, V> {
        ExtractState {
            raw: self.table.iter(),
            table: &mut self.table,
        }
    }
}

impl<K, V, S: Default> Default for HashMap<K, V, S> {
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> HashMap<K, V, S> {
    pub fn reserve(&mut self, additional: usize) {
        if additional > self.table.inner.growth_left {
            // Infallible: overflow panics and allocation failure aborts.
            let _ = self.reserve_rehash(additional, Fallibility::Infallible);
        }
    }
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        if additional > self.table.inner.growth_left {
            self.reserve_rehash(additional, Fallibility::Fallible)
        } else {
            Ok(())
        }
    }
    #[cold]
    #[inline(never)]
    fn reserve_rehash(
        &mut self,
        additional: usize,
        fallibility: Fallibility,
    ) -> Result<(), TryReserveError> {
        let hash_builder = &self.hash_builder;
        let hasher = |ctrl: *mut u8, index: usize| {
            // SAFETY: the table calls this only for slots holding an entry.
            hash_builder.hash_one(unsafe { &(*slot_at::<K, V>(ctrl, index)).0 })
        };
        self.table.reserve_rehash(additional, &hasher, fallibility)
    }
    /// Shrinks the table as far as its current entries allow.
    pub fn shrink_to_fit(&mut self) {
        self.shrink_to(0);
    }

    /// Shrinks the table while retaining space for at least `min_capacity` entries.
    pub fn shrink_to(&mut self, min_capacity: usize) {
        let hash_builder = &self.hash_builder;
        let hasher = |ctrl: *mut u8, index: usize| {
            // SAFETY: the table calls this only for slots holding an entry.
            hash_builder.hash_one(unsafe { &(*slot_at::<K, V>(ctrl, index)).0 })
        };
        let slot = RawTable::<K, V>::slot_layout();
        self.table.inner.shrink_to(slot, min_capacity, &hasher);
    }

    #[inline]
    fn find<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        if self.table.len() == 0 {
            return None;
        }
        self.table.find(self.hash_builder.hash_one(key), key)
    }
    pub fn get<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let index = self.find(key)?;
        Some(self.table.entry(index).1)
    }
    pub fn get_key_value<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let index = self.find(key)?;
        Some(self.table.entry(index))
    }
    pub fn get_mut<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let index = self.find(key)?;
        Some(self.table.entry_mut(index).1)
    }
    /// Returns mutable references to distinct values in the requested order.
    ///
    /// Panics if two keys refer to the same entry.
    pub fn get_disjoint_mut<Q: ?Sized + Hash + Eq, const N: usize>(
        &mut self,
        keys: [&Q; N],
    ) -> [Option<&mut V>; N]
    where
        K: Borrow<Q>,
    {
        let indices = keys.map(|key| self.find(key));
        for (position, index) in indices.iter().enumerate() {
            if index.is_some() && indices[..position].contains(index) {
                panic!("duplicate keys found");
            }
        }
        // SAFETY: the indices come from this table and every occupied index is distinct.
        unsafe { self.values_at(indices) }
    }
    /// Returns mutable references to the requested values.
    ///
    /// # Safety
    ///
    /// No two keys may refer to the same entry.
    pub unsafe fn get_disjoint_unchecked_mut<Q: ?Sized + Hash + Eq, const N: usize>(
        &mut self,
        keys: [&Q; N],
    ) -> [Option<&mut V>; N]
    where
        K: Borrow<Q>,
    {
        let indices = keys.map(|key| self.find(key));
        // SAFETY: the indices come from this table and the caller ensures uniqueness.
        unsafe { self.values_at(indices) }
    }
    unsafe fn values_at<const N: usize>(
        &mut self,
        indices: [Option<usize>; N],
    ) -> [Option<&mut V>; N] {
        let table = &mut self.table;
        indices.map(|index| {
            let index = index?;
            // SAFETY: each supplied index is full, in bounds and unique.
            Some(unsafe { &mut (*table.slot(index)).1 })
        })
    }
    pub fn contains_key<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(key).is_some()
    }
    /// The slot of `key`, or the vacant slot where it goes.
    #[inline]
    fn find_or_insert_slot(&mut self, hash: u64, key: &K) -> Result<usize, usize> {
        if self.table.inner.growth_left == 0 {
            self.reserve(1);
        }
        self.table.find_or_insert_slot(hash, key)
    }
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = self.hash_builder.hash_one(&key);
        match self.find_or_insert_slot(hash, &key) {
            Ok(index) => Some(mem::replace(self.table.entry_mut(index).1, value)),
            Err(index) => {
                self.table.insert_in_slot(hash, index, key, value);
                None
            }
        }
    }
    pub(super) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        let hash = self.hash_builder.hash_one(&key);
        match self.find_or_insert_slot(hash, &key) {
            // SAFETY: the slot is full; its key is replaced by an equal one.
            Ok(index) => Some(mem::replace(
                unsafe { &mut (*self.table.slot(index)).0 },
                key,
            )),
            Err(index) => {
                self.table.insert_in_slot(hash, index, key, value);
                None
            }
        }
    }
    pub fn remove<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }
    pub fn remove_entry<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let index = self.find(key)?;
        Some(self.table.erase(index))
    }
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        let hash = self.hash_builder.hash_one(&key);
        if self.table.len() != 0
            && let Some(index) = self.table.find(hash, &key)
        {
            return Entry::Occupied(OccupiedEntry {
                table: &mut self.table,
                index,
            });
        }
        self.reserve(1);
        let index = self.table.inner.find_insert_slot(hash);
        Entry::Vacant(VacantEntry {
            table: &mut self.table,
            index,
            hash,
            key,
        })
    }
}

impl<K: Eq + Hash, V, S: BuildHasher + Default> FromIterator<(K, V)> for HashMap<K, V, S> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Self::default();
        map.extend(iter);
        map
    }
}
impl<K: Eq + Hash, V, const N: usize> From<[(K, V); N]> for HashMap<K, V, RandomState> {
    fn from(values: [(K, V); N]) -> Self {
        values.into_iter().collect()
    }
}
impl<K: Eq + Hash, V, S: BuildHasher> Extend<(K, V)> for HashMap<K, V, S> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        // As hashbrown does: reserve the lower size bound, or half of it
        // once the map has entries, since keys may repeat.
        let iter = iter.into_iter();
        let additional = if self.is_empty() {
            iter.size_hint().0
        } else {
            iter.size_hint().0.div_ceil(2)
        };
        self.reserve(additional);
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}
impl<K: Eq + Hash, V: PartialEq, S: BuildHasher> PartialEq for HashMap<K, V, S> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}
impl<K: Eq + Hash, V: Eq, S: BuildHasher> Eq for HashMap<K, V, S> {}
impl<K: core::fmt::Debug, V: core::fmt::Debug, S> core::fmt::Debug for HashMap<K, V, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
impl<K: Eq + Hash + Borrow<Q>, V, S: BuildHasher, Q: ?Sized + Eq + Hash> Index<&Q>
    for HashMap<K, V, S>
{
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

// Entries borrow only the table, so the public entry types are independent
// of HashMap's S.
pub enum Entry<'a, K, V> {
    Occupied(OccupiedEntry<'a, K, V>),
    Vacant(VacantEntry<'a, K, V>),
}
pub struct OccupiedEntry<'a, K, V> {
    table: &'a mut RawTable<K, V>,
    index: usize,
}
/// A vacant entry; the table has room, and `index` is the slot it fills.
pub struct VacantEntry<'a, K, V> {
    table: &'a mut RawTable<K, V>,
    index: usize,
    hash: u64,
    key: K,
}
impl<'a, K, V> Entry<'a, K, V> {
    /// Sets the entry's value and returns the occupied entry.
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        match self {
            Self::Occupied(mut entry) => {
                entry.insert(value);
                entry
            }
            Self::Vacant(entry) => entry.insert_entry(value),
        }
    }

    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default),
        }
    }
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default()),
        }
    }
    /// Inserts a value computed from the key if the entry is vacant.
    pub fn or_insert_with_key<F: FnOnce(&K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => {
                let value = default(entry.key());
                entry.insert(value)
            }
        }
    }
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
    pub fn and_modify<F: FnOnce(&mut V)>(mut self, f: F) -> Self {
        if let Self::Occupied(entry) = &mut self {
            f(entry.get_mut());
        }
        self
    }
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => &entry.key,
        }
    }
}
impl<'a, K, V> OccupiedEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        self.table.entry(self.index).0
    }
    pub fn get(&self) -> &V {
        self.table.entry(self.index).1
    }
    pub fn get_mut(&mut self) -> &mut V {
        self.table.entry_mut(self.index).1
    }
    pub fn into_mut(self) -> &'a mut V {
        self.table.entry_mut(self.index).1
    }
    pub fn insert(&mut self, value: V) -> V {
        mem::replace(self.get_mut(), value)
    }
    pub fn remove_entry(self) -> (K, V) {
        self.table.erase(self.index)
    }
    pub fn remove(self) -> V {
        self.remove_entry().1
    }
}
impl<'a, K, V> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }
    pub fn into_key(self) -> K {
        self.key
    }
    pub fn insert(self, value: V) -> &'a mut V {
        self.insert_entry(value).into_mut()
    }

    /// Inserts a value and returns the newly occupied entry.
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        let index = self
            .table
            .insert_in_slot(self.hash, self.index, self.key, value);
        OccupiedEntry {
            table: self.table,
            index,
        }
    }
}

pub struct Iter<'a, K, V> {
    raw: RawIter,
    marker: PhantomData<&'a (K, V)>,
}
impl<K, V> Default for Iter<'_, K, V> {
    fn default() -> Self {
        Self {
            raw: RawIter::empty(),
            marker: PhantomData,
        }
    }
}
impl<'a, K, V> Clone for Iter<'a, K, V> {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw,
            marker: PhantomData,
        }
    }
}
impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.raw.next()?;
        // SAFETY: the slot is full and borrowed from the map for 'a.
        let (key, value) = unsafe { &*self.raw.slot::<K, V>(index) };
        Some((key, value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.raw.remaining, Some(self.raw.remaining))
    }
}
impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}
impl<K, V> FusedIterator for Iter<'_, K, V> {}
pub struct IterMut<'a, K, V> {
    raw: RawIter,
    marker: PhantomData<&'a mut (K, V)>,
}
impl<K, V> Default for IterMut<'_, K, V> {
    fn default() -> Self {
        Self {
            raw: RawIter::empty(),
            marker: PhantomData,
        }
    }
}
impl<'a, K, V> IterMut<'a, K, V> {
    /// The entries not yet yielded.
    fn remaining(&self) -> Iter<'_, K, V> {
        Iter {
            raw: self.raw,
            marker: PhantomData,
        }
    }
}
impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.raw.next()?;
        // SAFETY: the slot is full, borrowed mutably from the map for 'a,
        // and yielded once.
        let (key, value) = unsafe { &mut *self.raw.slot::<K, V>(index) };
        Some((key, value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.raw.remaining, Some(self.raw.remaining))
    }
}
impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}
impl<K, V> FusedIterator for IterMut<'_, K, V> {}

/// Owns the table; each entry's slot is marked EMPTY as it is yielded, so
/// dropping the table drops just the rest.
pub struct IntoIter<K, V> {
    raw: RawIter,
    table: RawTable<K, V>,
}
impl<K, V> IntoIter<K, V> {
    pub(super) fn remaining_entries(&self) -> impl Iterator<Item = (&K, &V)> {
        Iter {
            raw: self.raw,
            marker: PhantomData,
        }
    }
}
impl<K, V> Default for IntoIter<K, V> {
    fn default() -> Self {
        Self {
            raw: RawIter::empty(),
            table: RawTable::new(),
        }
    }
}
impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.raw.next()?;
        Some(self.table.take(index))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.raw.remaining, Some(self.raw.remaining))
    }
}
impl<K, V> ExactSizeIterator for IntoIter<K, V> {}
impl<K, V> FusedIterator for IntoIter<K, V> {}
impl<K, V, S> IntoIterator for HashMap<K, V, S> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        IntoIter {
            raw: self.table.iter(),
            table: self.table,
        }
    }
}
impl<'a, K, V, S> IntoIterator for &'a HashMap<K, V, S> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a, K, V, S> IntoIterator for &'a mut HashMap<K, V, S> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

pub struct Keys<'a, K, V> {
    inner: Iter<'a, K, V>,
}
impl<K, V> Default for Keys<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V> Clone for Keys<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for Keys<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, _)| key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for Keys<'_, K, V> {}
impl<K, V> FusedIterator for Keys<'_, K, V> {}
pub struct Values<'a, K, V> {
    inner: Iter<'a, K, V>,
}
impl<K, V> Default for Values<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V> Clone for Values<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for Values<'_, K, V> {}
impl<K, V> FusedIterator for Values<'_, K, V> {}
impl<K, V: core::fmt::Debug> core::fmt::Debug for Values<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
pub struct ValuesMut<'a, K, V> {
    inner: IterMut<'a, K, V>,
}
impl<K, V> Default for ValuesMut<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<'a, K, V> Iterator for ValuesMut<'a, K, V> {
    type Item = &'a mut V;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for ValuesMut<'_, K, V> {}
impl<K, V> FusedIterator for ValuesMut<'_, K, V> {}
impl<K, V: core::fmt::Debug> core::fmt::Debug for ValuesMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.remaining().map(|(_, value)| value))
            .finish()
    }
}
pub struct Drain<'a, K, V> {
    raw: RawIter,
    /// The map's table. Each entry's slot is marked EMPTY as it is yielded.
    table: RawTable<K, V>,
    /// Where the emptied table goes back to.
    home: &'a mut RawTable<K, V>,
}
impl<K, V> Drain<'_, K, V> {
    pub(super) fn remaining_entries(&self) -> impl Iterator<Item = (&K, &V)> {
        Iter {
            raw: self.raw,
            marker: PhantomData,
        }
    }
}
impl<K, V> Iterator for Drain<'_, K, V> {
    type Item = (K, V);
    #[inline]
    fn next(&mut self) -> Option<(K, V)> {
        let index = self.raw.next()?;
        Some(self.table.take(index))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.raw.remaining, Some(self.raw.remaining))
    }
}
impl<K, V> Drop for Drain<'_, K, V> {
    fn drop(&mut self) {
        // If an entry's destructor unwinds, the entries after it are leaked
        // and the table is freed, leaving the map without one.
        if self.table.len() == 0 {
            self.table.inner.clear_no_drop();
        } else {
            self.table.clear();
        }
        *self.home = mem::replace(&mut self.table, RawTable::new());
    }
}
impl<K, V> ExactSizeIterator for Drain<'_, K, V> {}
impl<K, V> FusedIterator for Drain<'_, K, V> {}

pub(super) struct ExtractState<'a, K, V> {
    raw: RawIter,
    table: &'a mut RawTable<K, V>,
}

impl<K, V> ExtractState<'_, K, V> {
    pub(super) fn next(&mut self, mut pred: impl FnMut(&K, &mut V) -> bool) -> Option<(K, V)> {
        while let Some(index) = self.raw.next() {
            let (key, value) = self.table.entry_mut(index);
            if pred(key, value) {
                return Some(self.table.erase(index));
            }
        }
        None
    }

    pub(super) fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.raw.remaining))
    }
}

/// A lazy iterator removing selected entries of a hash map.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, K, V, F> {
    state: ExtractState<'a, K, V>,
    pred: F,
}

impl<K, V, F: FnMut(&K, &mut V) -> bool> Iterator for ExtractIf<'_, K, V, F> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.state.next(&mut self.pred)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.state.size_hint()
    }
}

impl<K, V, F: FnMut(&K, &mut V) -> bool> FusedIterator for ExtractIf<'_, K, V, F> {}

impl<K: core::fmt::Debug, V: core::fmt::Debug, F> core::fmt::Debug for ExtractIf<'_, K, V, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtractIf").finish_non_exhaustive()
    }
}

pub struct IntoKeys<K, V> {
    inner: IntoIter<K, V>,
}
impl<K, V> Default for IntoKeys<K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for IntoKeys<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.remaining_entries().map(|(key, _)| key))
            .finish()
    }
}
impl<K, V> Iterator for IntoKeys<K, V> {
    type Item = K;
    fn next(&mut self) -> Option<K> {
        self.inner.next().map(|(key, _)| key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for IntoKeys<K, V> {}
impl<K, V> FusedIterator for IntoKeys<K, V> {}
pub struct IntoValues<K, V> {
    inner: IntoIter<K, V>,
}
impl<K, V> Default for IntoValues<K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for IntoValues<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.remaining_entries().map(|(_, value)| value))
            .finish()
    }
}
impl<K, V> Iterator for IntoValues<K, V> {
    type Item = V;
    fn next(&mut self) -> Option<V> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for IntoValues<K, V> {}
impl<K, V> FusedIterator for IntoValues<K, V> {}

impl<'a, K: 'a + Copy + Eq + Hash, V: 'a + Copy, S: BuildHasher> Extend<(&'a K, &'a V)>
    for HashMap<K, V, S>
{
    fn extend<I: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, iter: I) {
        self.extend(iter.into_iter().map(|(&key, &value)| (key, value)));
    }
}

impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Entry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Occupied(entry) => f.debug_tuple("Entry").field(entry).finish(),
            Self::Vacant(entry) => f.debug_tuple("Entry").field(entry).finish(),
        }
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for OccupiedEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OccupiedEntry")
            .field("key", self.key())
            .field("value", self.get())
            .finish_non_exhaustive()
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for VacantEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("VacantEntry").field(self.key()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Iter<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IterMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.remaining()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IntoIter<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.remaining_entries()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Drain<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.remaining_entries()).finish()
    }
}
