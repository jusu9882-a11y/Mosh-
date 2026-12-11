//! Runtime allocation primitives used by Mosh's low-level memory layer.
//!
//! Allocations own their storage and release it with the exact layout used at
//! creation. Safe byte operations are bounds checked. Raw pointer access is
//! explicitly unsafe because the caller must uphold pointer validity,
//! aliasing, initialization, and lifetime rules.

use std::alloc::{alloc, dealloc, Layout};
use std::fmt;
use std::ptr::NonNull;
use std::sync::Arc;

use crate::layout::{compute_layout, LayoutError, LayoutType, TargetDataLayout};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationError {
    InvalidLayout {
        size: usize,
        align: usize,
    },
    OutOfMemory {
        size: usize,
        align: usize,
    },
    OutOfBounds {
        offset: usize,
        length: usize,
        allocation_size: usize,
    },
}

impl fmt::Display for AllocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLayout { size, align } => write!(
                f,
                "invalid allocation layout: size {size}, alignment {align}"
            ),
            Self::OutOfMemory { size, align } => {
                write!(f, "allocation failed: size {size}, alignment {align}")
            }
            Self::OutOfBounds {
                offset,
                length,
                allocation_size,
            } => write!(
                f,
                "memory range {offset}..{} exceeds allocation size {allocation_size}",
                offset.saturating_add(*length)
            ),
        }
    }
}

impl std::error::Error for AllocationError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeTypeAllocationError {
    Layout(LayoutError),
    Allocation(AllocationError),
}

impl fmt::Display for RuntimeTypeAllocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(error) => write!(f, "cannot lay out runtime type: {error}"),
            Self::Allocation(error) => write!(f, "cannot allocate runtime type: {error}"),
        }
    }
}

impl std::error::Error for RuntimeTypeAllocationError {}

/// A pluggable allocator for Mosh runtime memory.
///
/// # Safety
/// Implementations must return either null or a unique, valid allocation for
/// the supplied layout, and must release allocations with the same layout.
pub unsafe trait MemoryAllocator: Send + Sync {
    /// # Safety
    /// The layout must be valid and non-zero-sized. The returned pointer must
    /// be suitably aligned and valid for the full layout until deallocated.
    unsafe fn allocate(&self, layout: Layout) -> *mut u8;

    /// # Safety
    /// The pointer must have been returned by this allocator for this exact
    /// layout and must not have been deallocated previously.
    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout);
}

#[derive(Debug, Default)]
pub struct GlobalAllocator;

unsafe impl MemoryAllocator for GlobalAllocator {
    unsafe fn allocate(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds the MemoryAllocator contract.
        unsafe { alloc(layout) }
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        // SAFETY: caller upholds the MemoryAllocator contract.
        unsafe { dealloc(pointer.as_ptr(), layout) };
    }
}

/// An owned, zero-initialized allocation with a fixed size and alignment.
///
/// Zero-sized values reserve one physical byte so their pointer retains the
/// requested alignment; safe byte operations still expose a logical size of zero.
pub struct Allocation {
    pointer: NonNull<u8>,
    layout: Layout,
    size: usize,
    allocator: Arc<dyn MemoryAllocator>,
}

impl fmt::Debug for Allocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Allocation")
            .field("size", &self.size())
            .field("align", &self.align())
            .finish()
    }
}

impl Allocation {
    /// Allocates storage using the compiler's target-aware layout for a type.
    pub fn for_type(
        ty: &LayoutType,
        target: TargetDataLayout,
    ) -> Result<Self, RuntimeTypeAllocationError> {
        let layout = compute_layout(ty, target).map_err(RuntimeTypeAllocationError::Layout)?;
        Self::zeroed(layout.size, layout.align).map_err(RuntimeTypeAllocationError::Allocation)
    }

    pub fn zeroed(size: usize, align: usize) -> Result<Self, AllocationError> {
        Self::zeroed_with_allocator(size, align, Arc::new(GlobalAllocator))
    }

    pub fn zeroed_with_allocator(
        size: usize,
        align: usize,
        allocator: Arc<dyn MemoryAllocator>,
    ) -> Result<Self, AllocationError> {
        // Reserve one physical byte for a logical zero-sized allocation so
        // the returned pointer still satisfies the requested alignment.
        let physical_size = size.max(1);
        let layout = Layout::from_size_align(physical_size, align)
            .map_err(|_| AllocationError::InvalidLayout { size, align })?;

        // SAFETY: layout is valid and non-zero-sized; the allocator contract
        // guarantees a unique allocation with this exact layout.
        let raw = unsafe { allocator.allocate(layout) };
        let pointer = NonNull::new(raw).ok_or(AllocationError::OutOfMemory { size, align })?;

        // SAFETY: raw points to physical_size writable bytes as guaranteed by
        // the allocator contract.
        unsafe { std::ptr::write_bytes(pointer.as_ptr(), 0, physical_size) };

        Ok(Self {
            pointer,
            layout,
            size,
            allocator,
        })
    }

    pub fn size(&self) -> usize {
        self.size
    }
    pub fn align(&self) -> usize {
        self.layout.align()
    }
    pub fn is_empty(&self) -> bool {
        self.size() == 0
    }

    fn checked_range(&self, offset: usize, length: usize) -> Result<(), AllocationError> {
        let end = offset
            .checked_add(length)
            .ok_or(AllocationError::OutOfBounds {
                offset,
                length,
                allocation_size: self.size(),
            })?;
        if end > self.size() {
            return Err(AllocationError::OutOfBounds {
                offset,
                length,
                allocation_size: self.size(),
            });
        }
        Ok(())
    }

    pub fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<(), AllocationError> {
        self.checked_range(offset, bytes.len())?;
        if bytes.is_empty() {
            return Ok(());
        }
        // SAFETY: range checked; allocation is live and mutably borrowed;
        // input slice cannot alias this allocation.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.pointer.as_ptr().add(offset),
                bytes.len(),
            );
        }
        Ok(())
    }

    pub fn read(&self, offset: usize, length: usize) -> Result<Vec<u8>, AllocationError> {
        self.checked_range(offset, length)?;
        let mut result = vec![0; length];
        if length == 0 {
            return Ok(result);
        }
        // SAFETY: range checked, allocation is live, and result is a distinct
        // initialized buffer of exactly length bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.pointer.as_ptr().add(offset),
                result.as_mut_ptr(),
                length,
            );
        }
        Ok(result)
    }

    /// Exposes the raw mutable address. Dereferencing it, creating references
    /// from it, and pointer arithmetic require the caller to uphold Rust's
    /// pointer validity, aliasing, initialization, and lifetime rules.
    ///
    /// # Safety
    /// The caller must not use the pointer after this allocation is dropped,
    /// must preserve alignment and bounds, and must obey aliasing rules.
    pub unsafe fn as_mut_ptr(&mut self) -> *mut u8 {
        self.pointer.as_ptr()
    }

    /// Exposes the raw const address. It must not outlive this allocation.
    pub fn as_ptr(&self) -> *const u8 {
        self.pointer.as_ptr()
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: this pointer was returned by this allocator with the
        // stored layout and has not been released before.
        unsafe { self.allocator.deallocate(self.pointer, self.layout) };
    }
}

/// Owned UTF-8 string storage with a stable C-compatible header.
///
/// The payload is owned by this value. Its fields are private so safe callers
/// cannot violate allocation or UTF-8 invariants. The header is repr(C).
#[repr(C)]
pub struct RuntimeString {
    data: *mut u8,
    len: usize,
    capacity: usize,
}

impl RuntimeString {
    /// Copy a UTF-8 string into runtime-owned storage.
    pub fn new(value: &str) -> Self {
        let mut bytes = value.as_bytes().to_vec();
        let result = Self {
            data: bytes.as_mut_ptr(),
            len: bytes.len(),
            capacity: bytes.capacity(),
        };
        std::mem::forget(bytes);
        result
    }

    /// Borrow the string as UTF-8.
    pub fn as_str(&self) -> &str {
        // SAFETY: constructors guarantee valid UTF-8 for the owned bytes.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.data, self.len)) }
    }

    pub fn as_ptr(&self) -> *const u8 { self.data.cast_const() }
    pub fn len(&self) -> usize { self.len }
    pub fn is_empty(&self) -> bool { self.len == 0 }

    /// Transfer ownership of the allocation to an ABI caller.
    pub fn into_raw_parts(self) -> (*mut u8, usize, usize) {
        let this = std::mem::ManuallyDrop::new(self);
        (this.data, this.len, this.capacity)
    }

    /// Reconstruct an owned string from a previously transferred allocation.
    ///
    /// # Safety
    /// The parts must be the exact parts of a live Rust Vec<u8>, capacity must
    /// be at least len, bytes must be valid UTF-8, and ownership transfers once.
    pub unsafe fn from_raw_parts(
        data: *mut u8,
        len: usize,
        capacity: usize,
    ) -> Result<Self, std::str::Utf8Error> {
        // SAFETY: allocation validity and ownership are the caller's contract.
        let bytes = unsafe { Vec::from_raw_parts(data, len, capacity) };
        std::str::from_utf8(&bytes)?;
        let mut bytes = std::mem::ManuallyDrop::new(bytes);
        Ok(Self { data: bytes.as_mut_ptr(), len: bytes.len(), capacity: bytes.capacity() })
    }
}

impl Clone for RuntimeString {
    fn clone(&self) -> Self { Self::new(self.as_str()) }
}
impl std::fmt::Debug for RuntimeString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RuntimeString").field(&self.as_str()).finish()
    }
}
impl PartialEq for RuntimeString {
    fn eq(&self, other: &Self) -> bool { self.as_str() == other.as_str() }
}
impl Eq for RuntimeString {}
impl Drop for RuntimeString {
    fn drop(&mut self) {
        // SAFETY: this value uniquely owns the Vec allocation captured at construction.
        unsafe { drop(Vec::from_raw_parts(self.data, self.len, self.capacity)); }
    }
}
impl From<&str> for RuntimeString {
    fn from(value: &str) -> Self { Self::new(value) }
}
impl std::fmt::Display for RuntimeString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Dynamically sized owned collection with a C-compatible data/length/capacity
/// header. The element type must have a compatible layout before this header
/// is shared with a foreign caller.
#[repr(C)]
pub struct RuntimeList<T> {
    data: *mut T,
    len: usize,
    capacity: usize,
    marker: std::marker::PhantomData<T>,
}

impl<T> RuntimeList<T> {
    pub fn new() -> Self {
        Self {
            data: std::ptr::NonNull::<T>::dangling().as_ptr(),
            len: 0,
            capacity: 0,
            marker: std::marker::PhantomData,
        }
    }

    pub fn len(&self) -> usize { self.len }
    pub fn is_empty(&self) -> bool { self.len == 0 }
    pub fn capacity(&self) -> usize { self.capacity }

    pub fn as_slice(&self) -> &[T] {
        // SAFETY: the fields always describe the live Vec allocation.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: &mut self guarantees exclusive access to the elements.
        unsafe { std::slice::from_raw_parts_mut(self.data, self.len) }
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.as_slice().get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.as_mut_slice().get_mut(index)
    }

    pub fn push(&mut self, value: T) {
        // Keep the reconstructed Vec in ManuallyDrop while growing it. If
        // Vec::push panics (for example, on capacity overflow), unwinding must
        // not free the allocation while self still stores its original parts.
        // SAFETY: this object uniquely owns the allocation represented by its fields.
        let mut values = std::mem::ManuallyDrop::new(unsafe {
            Vec::from_raw_parts(self.data, self.len, self.capacity)
        });
        values.push(value);
        self.data = values.as_mut_ptr();
        self.len = values.len();
        self.capacity = values.capacity();
    }

    pub fn pop(&mut self) -> Option<T> {
        // SAFETY: this object uniquely owns the allocation represented by its fields.
        let mut values = unsafe { Vec::from_raw_parts(self.data, self.len, self.capacity) };
        let result = values.pop();
        self.data = values.as_mut_ptr();
        self.len = values.len();
        self.capacity = values.capacity();
        std::mem::forget(values);
        result
    }

    pub fn into_raw_parts(self) -> (*mut T, usize, usize) {
        let this = std::mem::ManuallyDrop::new(self);
        (this.data, this.len, this.capacity)
    }

    /// # Safety
    /// Parts must be the exact parts of a live Vec<T> allocation, with
    /// capacity >= len, transferred to this value exactly once.
    pub unsafe fn from_raw_parts(data: *mut T, len: usize, capacity: usize) -> Self {
        Self { data, len, capacity, marker: std::marker::PhantomData }
    }
}

impl<T> Default for RuntimeList<T> {
    fn default() -> Self { Self::new() }
}
impl<T: Clone> Clone for RuntimeList<T> {
    fn clone(&self) -> Self {
        let mut cloned = Self::new();
        for value in self.as_slice() { cloned.push(value.clone()); }
        cloned
    }
}
impl<T: std::fmt::Debug> std::fmt::Debug for RuntimeList<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}
impl<T: PartialEq> PartialEq for RuntimeList<T> {
    fn eq(&self, other: &Self) -> bool { self.as_slice() == other.as_slice() }
}
impl<T: Eq> Eq for RuntimeList<T> {}
impl<T> Drop for RuntimeList<T> {
    fn drop(&mut self) {
        // SAFETY: this value uniquely owns the Vec allocation captured at construction.
        unsafe { drop(Vec::from_raw_parts(self.data, self.len, self.capacity)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_string_owns_utf8_and_clones_independently() {
        let original = RuntimeString::new("Mosh 🦀");
        let cloned = original.clone();
        assert_eq!(original.as_str(), "Mosh 🦀");
        assert_eq!(cloned.as_str(), "Mosh 🦀");
        assert_eq!(original, cloned);
        assert_eq!(original.len(), "Mosh 🦀".len());
        assert!(!original.is_empty());
    }

    #[test]
    fn runtime_string_round_trips_ownership_through_raw_abi_parts() {
        let value = RuntimeString::new("native runtime");
        let (data, len, capacity) = value.into_raw_parts();
        // SAFETY: these exact parts were just transferred from RuntimeString.
        let restored = unsafe { RuntimeString::from_raw_parts(data, len, capacity) }.unwrap();
        assert_eq!(restored.as_str(), "native runtime");
    }

    #[test]
    fn runtime_string_supports_empty_values() {
        let value = RuntimeString::new("");
        assert!(value.is_empty());
        assert_eq!(value.as_str(), "");
    }

    #[test]
    fn runtime_list_grows_indexes_pops_and_clones() {
        let mut values = RuntimeList::new();
        values.push(10);
        values.push(20);
        values.push(30);
        assert_eq!(values.len(), 3);
        assert_eq!(values.get(1), Some(&20));
        *values.get_mut(1).unwrap() = 25;
        assert_eq!(values.pop(), Some(30));
        let cloned = values.clone();
        assert_eq!(cloned.as_slice(), &[10, 25]);
        assert_eq!(values.as_slice(), &[10, 25]);
    }

    #[test]
    fn runtime_list_transfers_ownership_through_raw_parts() {
        let mut values = RuntimeList::new();
        values.push(String::from("owned"));
        let (data, len, capacity) = values.into_raw_parts();
        // SAFETY: these exact parts were just transferred from RuntimeList.
        let restored = unsafe { RuntimeList::from_raw_parts(data, len, capacity) };
        assert_eq!(restored.get(0).map(String::as_str), Some("owned"));
    }

    #[test]
    fn runtime_list_handles_empty_storage() {
        let values = RuntimeList::<u64>::new();
        assert!(values.is_empty());
        assert!(values.as_slice().is_empty());
    }

    #[test]
    fn allocation_failure_is_reported_without_constructing_invalid_memory() {
        struct FailingAllocator;

        unsafe impl MemoryAllocator for FailingAllocator {
            unsafe fn allocate(&self, _layout: Layout) -> *mut u8 {
                std::ptr::null_mut()
            }

            unsafe fn deallocate(&self, _pointer: NonNull<u8>, _layout: Layout) {
                panic!("deallocate must not run when allocation fails");
            }
        }

        let result = Allocation::zeroed_with_allocator(64, 8, Arc::new(FailingAllocator));
        assert!(matches!(
            result,
            Err(AllocationError::OutOfMemory { size: 64, align: 8 })
        ));
    }

    #[test]
    fn rejects_size_overflow_in_memory_ranges() {
        let allocation = Allocation::zeroed(8, 8).unwrap();
        assert!(matches!(
            allocation.read(usize::MAX, 1),
            Err(AllocationError::OutOfBounds { .. })
        ));
        assert!(matches!(
            allocation.read(usize::MAX - 1, usize::MAX),
            Err(AllocationError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn allocates_storage_from_compiler_type_layout() {
        let ty = LayoutType::Struct {
            name: "Pair".into(),
            fields: vec![
                crate::layout::StructField {
                    name: "flag".into(),
                    ty: LayoutType::Bool,
                },
                crate::layout::StructField {
                    name: "value".into(),
                    ty: LayoutType::Int { bits: 64 },
                },
            ],
        };
        let allocation = Allocation::for_type(&ty, TargetDataLayout::LINUX_X86_64).unwrap();
        assert_eq!(allocation.size(), 16);
        assert_eq!(allocation.align(), 8);
    }

    #[test]
    fn uses_the_same_custom_allocator_for_allocate_and_deallocate() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingAllocator {
            allocations: Arc<AtomicUsize>,
            deallocations: Arc<AtomicUsize>,
        }

        unsafe impl MemoryAllocator for CountingAllocator {
            unsafe fn allocate(&self, layout: Layout) -> *mut u8 {
                self.allocations.fetch_add(1, Ordering::SeqCst);
                // SAFETY: this delegates the valid layout to the global allocator.
                unsafe { GlobalAllocator.allocate(layout) }
            }

            unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
                self.deallocations.fetch_add(1, Ordering::SeqCst);
                // SAFETY: pointer/layout are the pair returned by allocate above.
                unsafe { GlobalAllocator.deallocate(pointer, layout) };
            }
        }

        let allocations = Arc::new(AtomicUsize::new(0));
        let deallocations = Arc::new(AtomicUsize::new(0));
        let allocator = Arc::new(CountingAllocator {
            allocations: allocations.clone(),
            deallocations: deallocations.clone(),
        });

        {
            let _memory = Allocation::zeroed_with_allocator(24, 8, allocator).unwrap();
            assert_eq!(allocations.load(Ordering::SeqCst), 1);
            assert_eq!(deallocations.load(Ordering::SeqCst), 0);
        }

        assert_eq!(deallocations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn creates_zero_initialized_aligned_memory() {
        let allocation = Allocation::zeroed(32, 16).unwrap();
        assert_eq!(allocation.size(), 32);
        assert_eq!(allocation.align(), 16);
        assert_eq!((allocation.as_ptr() as usize) % 16, 0);
        assert_eq!(allocation.read(0, 32).unwrap(), vec![0; 32]);
    }

    #[test]
    fn writes_and_reads_bytes_at_offsets() {
        let mut allocation = Allocation::zeroed(8, 8).unwrap();
        allocation.write(2, &[10, 20, 30]).unwrap();
        assert_eq!(
            allocation.read(0, 8).unwrap(),
            vec![0, 0, 10, 20, 30, 0, 0, 0]
        );
    }

    #[test]
    fn rejects_ranges_beyond_allocation() {
        let mut allocation = Allocation::zeroed(4, 1).unwrap();
        assert!(matches!(
            allocation.write(3, &[1, 2]),
            Err(AllocationError::OutOfBounds { .. })
        ));
        assert!(matches!(
            allocation.read(usize::MAX, 2),
            Err(AllocationError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn accepts_zero_sized_allocation() {
        let allocation = Allocation::zeroed(0, 8).unwrap();
        assert!(allocation.is_empty());
        assert!(allocation.read(0, 0).unwrap().is_empty());
        assert!(!allocation.as_ptr().is_null());
    }

    #[test]
    fn rejects_invalid_alignment() {
        assert!(matches!(
            Allocation::zeroed(8, 3),
            Err(AllocationError::InvalidLayout { .. })
        ));
        assert!(matches!(
            Allocation::zeroed(8, 0),
            Err(AllocationError::InvalidLayout { .. })
        ));
    }
}
