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
    InvalidUtf8,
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
            Self::InvalidUtf8 => f.write_str("string data is not valid UTF-8"),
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

/// C-compatible ownership descriptor for transferring a MoshString across an ABI boundary.
///
/// The data pointer is not NUL-terminated. Consumers must use length and must
/// return ownership exactly once with MoshString::from_raw_parts.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoshStringRawParts {
    pub data: *mut u8,
    pub length: usize,
    pub capacity: usize,
}

/// An owned, length-aware UTF-8 byte string used by the native runtime.
///
/// The representation stores its byte length and capacity separately from
/// the data pointer, so embedded NUL bytes are valid and no C-string scan is
/// required. Ownership is unique: moving this value transfers its allocation;
/// dropping it releases the backing storage through Allocation.
pub struct MoshString {
    storage: Allocation,
    length: usize,
    capacity: usize,
}

impl fmt::Debug for MoshString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MoshString")
            .field("length", &self.length)
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl MoshString {
    /// Creates an empty owned string with the requested byte capacity.
    pub fn with_capacity(capacity: usize) -> Result<Self, AllocationError> {
        Ok(Self {
            storage: Allocation::zeroed(capacity, 1)?,
            length: 0,
            capacity,
        })
    }

    /// Copies valid UTF-8 bytes into a new owned string. Embedded NUL bytes are valid.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AllocationError> {
        std::str::from_utf8(bytes).map_err(|_| AllocationError::InvalidUtf8)?;
        let mut value = Self::with_capacity(bytes.len())?;
        value.storage.write(0, bytes)?;
        value.length = bytes.len();
        Ok(value)
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Returns the stable data address while this string remains alive.
    /// The pointer is not NUL-terminated and must be used with len().
    pub fn as_ptr(&self) -> *const u8 {
        self.storage.as_ptr()
    }

    /// Copies the initialized bytes into a Rust-owned vector.
    pub fn to_bytes(&self) -> Result<Vec<u8>, AllocationError> {
        self.storage.read(0, self.length)
    }

    /// Ensures room for at least additional more bytes.
    pub fn reserve(&mut self, additional: usize) -> Result<(), AllocationError> {
        let required = self
            .length
            .checked_add(additional)
            .ok_or(AllocationError::OutOfBounds {
                offset: self.length,
                length: additional,
                allocation_size: self.capacity,
            })?;
        if required <= self.capacity {
            return Ok(());
        }

        let doubled = self.capacity.saturating_mul(2);
        let new_capacity = required.max(doubled).max(8);
        let mut replacement = Allocation::zeroed(new_capacity, 1)?;
        replacement.write(0, &self.storage.read(0, self.length)?)?;
        self.storage = replacement;
        self.capacity = new_capacity;
        Ok(())
    }

    /// Appends valid UTF-8 bytes, preserving embedded NUL bytes.
    /// Validation happens before mutation, so invalid input leaves the string unchanged.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), AllocationError> {
        let mut combined = self.to_bytes()?;
        combined.extend_from_slice(bytes);
        std::str::from_utf8(&combined).map_err(|_| AllocationError::InvalidUtf8)?;

        self.reserve(bytes.len())?;
        self.storage.write(self.length, bytes)?;
        self.length += bytes.len();
        Ok(())
    }

    /// Appends a Rust string slice without requiring the caller to encode it first.
    pub fn push_str(&mut self, value: &str) -> Result<(), AllocationError> {
        self.push_bytes(value.as_bytes())
    }

    /// Transfers this string's allocation to an ABI caller.
    ///
    /// The returned pointer is not NUL-terminated. The caller must preserve
    /// the descriptor and return it exactly once to from_raw_parts.
    pub fn into_raw_parts(self) -> MoshStringRawParts {
        use std::mem::ManuallyDrop;

        let value = ManuallyDrop::new(self);
        // SAFETY: ManuallyDrop prevents the MoshString destructor from running;
        // this moves its sole Allocation owner out for explicit disassembly.
        let storage = unsafe { std::ptr::read(&value.storage) };
        let storage = ManuallyDrop::new(storage);
        let parts = MoshStringRawParts {
            data: storage.pointer.as_ptr(),
            length: value.length,
            capacity: value.capacity,
        };
        // MoshString currently allocates through GlobalAllocator. Drop the
        // allocator handle without releasing the transferred data allocation.
        let allocator = unsafe { std::ptr::read(&storage.allocator) };
        drop(allocator);
        parts
    }

    /// Reclaims a descriptor previously returned by into_raw_parts.
    ///
    /// # Safety
    /// data must be the unique live allocation transferred by
    /// MoshString::into_raw_parts, with its original capacity unchanged.
    /// length must not exceed capacity. The descriptor must not have been
    /// reclaimed or freed before.
    pub unsafe fn from_raw_parts(parts: MoshStringRawParts) -> Result<Self, AllocationError> {
        let invalid_layout = || AllocationError::InvalidLayout {
            size: parts.capacity,
            align: 1,
        };
        if parts.length > parts.capacity {
            return Err(invalid_layout());
        }
        let pointer = NonNull::new(parts.data).ok_or_else(invalid_layout)?;
        let layout = Layout::from_size_align(parts.capacity.max(1), 1)
            .map_err(|_| invalid_layout())?;

        // SAFETY: the caller guarantees that data points to a live allocation
        // of capacity bytes transferred by into_raw_parts.
        let bytes = unsafe { std::slice::from_raw_parts(parts.data, parts.length) };
        if std::str::from_utf8(bytes).is_err() {
            // The descriptor consumed the allocation. Do not leak it when
            // validation fails; it was allocated by GlobalAllocator.
            // SAFETY: pointer and layout are the original transferred pair.
            unsafe { GlobalAllocator.deallocate(pointer, layout) };
            return Err(AllocationError::InvalidUtf8);
        }

        Ok(Self {
            storage: Allocation {
                pointer,
                layout,
                size: parts.capacity,
                allocator: Arc::new(GlobalAllocator),
            },
            length: parts.length,
            capacity: parts.capacity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn mosh_string_tracks_length_and_preserves_embedded_nul_bytes() {
        let value = MoshString::from_bytes(b"mosh\0runtime").unwrap();
        assert_eq!(value.len(), 12);
        assert_eq!(value.to_bytes().unwrap(), b"mosh\0runtime");
        assert!(!value.as_ptr().is_null());
    }

    #[test]
    fn mosh_string_grows_capacity_and_appends_bytes() {
        let mut value = MoshString::with_capacity(2).unwrap();
        value.push_bytes(b"ab").unwrap();
        let old_capacity = value.capacity();
        value.push_bytes(b"c\0d").unwrap();

        assert!(value.capacity() > old_capacity);
        assert_eq!(value.len(), 5);
        assert_eq!(value.to_bytes().unwrap(), b"abc\0d");
    }

    #[test]
    fn mosh_string_reserve_does_not_change_contents_or_length() {
        let mut value = MoshString::from_bytes(b"owned").unwrap();
        value.reserve(64).unwrap();

        assert!(value.capacity() >= 69);
        assert_eq!(value.len(), 5);
        assert_eq!(value.to_bytes().unwrap(), b"owned");
    }

    #[test]
    fn mosh_string_move_transfers_the_owned_value() {
        let original = MoshString::from_bytes(b"move me").unwrap();
        let pointer = original.as_ptr();
        let moved = original;

        assert_eq!(moved.as_ptr(), pointer);
        assert_eq!(moved.to_bytes().unwrap(), b"move me");
    }
    #[test]
    fn mosh_string_raw_parts_round_trip_transfers_allocation_ownership() {
        let original = MoshString::from_bytes(b"abi\0transfer").unwrap();
        let original_pointer = original.as_ptr();
        let parts = original.into_raw_parts();

        assert_eq!(parts.data.cast_const(), original_pointer);
        assert_eq!(parts.length, 12);
        assert!(parts.capacity >= parts.length);

        // SAFETY: parts came directly from into_raw_parts above and has not
        // been read, freed, or reclaimed by another owner.
        let restored = unsafe { MoshString::from_raw_parts(parts) }.unwrap();
        assert_eq!(restored.as_ptr(), original_pointer);
        assert_eq!(restored.to_bytes().unwrap(), b"abi\0transfer");
    }

    #[test]
    fn reclaiming_invalid_utf8_raw_parts_returns_error_and_consumes_allocation() {
        let original = MoshString::from_bytes(b"x").unwrap();
        let mut parts = original.into_raw_parts();

        // SAFETY: this is the unique transferred allocation and byte zero is
        // within its one-byte capacity.
        unsafe { parts.data.write(0xFF) };

        // SAFETY: the descriptor still owns the original live allocation;
        // from_raw_parts must reject invalid UTF-8 and release that allocation.
        let result = unsafe { MoshString::from_raw_parts(parts) };
        assert_eq!(result.err(), Some(AllocationError::InvalidUtf8));
    }

    #[test]
    fn mosh_string_raw_parts_round_trip_preserves_empty_zero_capacity_storage() {
        let original = MoshString::with_capacity(0).unwrap();
        let parts = original.into_raw_parts();

        assert!(!parts.data.is_null());
        assert_eq!(parts.length, 0);
        assert_eq!(parts.capacity, 0);

        // SAFETY: parts came directly from into_raw_parts and this is the
        // sole reconstruction attempt for the transferred allocation.
        let restored = unsafe { MoshString::from_raw_parts(parts) }.unwrap();
        assert!(restored.is_empty());
        assert_eq!(restored.capacity(), 0);
        assert!(restored.to_bytes().unwrap().is_empty());
    }

    #[test]
    fn mosh_string_rejects_invalid_utf8_without_mutating_existing_value() {
        let mut value = MoshString::from_bytes(b"valid").unwrap();
        assert_eq!(value.push_bytes(&[0xFF]), Err(AllocationError::InvalidUtf8));
        assert_eq!(value.to_bytes().unwrap(), b"valid");
        assert_eq!(
            MoshString::from_bytes(&[0xFF]).err(),
            Some(AllocationError::InvalidUtf8)
        );
    }
}
