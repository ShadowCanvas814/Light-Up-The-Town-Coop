//! Safe wrappers around UE 5.4.4 `FMemory::{Malloc, Realloc, Free}`, RAII `UeFString`,
//! `TArray` growth helpers, and Win32 virtual-memory readability guards.

use crate::aob::EngineGlobals;
use crate::types::{FString, TArray};
use core::ffi::c_void;
use core::mem::size_of;
use windows_sys::Win32::System::Memory::{
    VirtualQuery, MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY,
};

/// Default UE alignment constant (`DEFAULT_ALIGNMENT = 0`).
pub const DEFAULT_ALIGNMENT: u32 = 0;

/// Check whether `[addr, addr + len)` is backed by committed, readable virtual memory.
pub fn is_readable_range(addr: usize, len: usize) -> bool {
    if addr == 0 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
        let queried = unsafe {
            VirtualQuery(
                cur as *const c_void,
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || mbi.State != MEM_COMMIT {
            return false;
        }
        let prot = mbi.Protect;
        if (prot & PAGE_GUARD) != 0 || (prot & PAGE_NOACCESS) != 0 {
            return false;
        }
        let readable = (prot
            & (PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY))
            != 0;
        if !readable {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

/// Wrapper for UE `FMemory::{Malloc, Realloc, Free}` resolved from `EngineGlobals`.
#[derive(Debug, Clone, Copy)]
pub struct FMemory {
    malloc_addr: usize,
    realloc_addr: usize,
    free_addr: usize,
}

impl FMemory {
    pub const fn from_globals(g: &EngineGlobals) -> Self {
        Self {
            malloc_addr: g.fmemory_malloc,
            realloc_addr: g.fmemory_realloc,
            free_addr: g.fmemory_free,
        }
    }

    pub const fn is_valid(&self) -> bool {
        self.malloc_addr != 0 && self.realloc_addr != 0 && self.free_addr != 0
    }

    /// Allocate `count` bytes with `alignment` via UE's `FMemory::Malloc` (`0x00fcba90`).
    ///
    /// # Safety
    /// Must be called inside the UE process after `GMalloc` is initialized.
    pub unsafe fn malloc(&self, count: usize, alignment: u32) -> *mut c_void {
        if self.malloc_addr == 0 {
            return core::ptr::null_mut();
        }
        type FnMalloc = unsafe extern "C" fn(usize, u32) -> *mut c_void;
        let f: FnMalloc = core::mem::transmute(self.malloc_addr);
        f(count, alignment)
    }

    /// Reallocate `original` to `count` bytes via UE's `FMemory::Realloc` (`0x00fce340`).
    ///
    /// # Safety
    /// `original` must be null or previously allocated by UE's `FMemory`.
    pub unsafe fn realloc(&self, original: *mut c_void, count: usize, alignment: u32) -> *mut c_void {
        if self.realloc_addr == 0 {
            return core::ptr::null_mut();
        }
        type FnRealloc = unsafe extern "C" fn(*mut c_void, usize, u32) -> *mut c_void;
        let f: FnRealloc = core::mem::transmute(self.realloc_addr);
        f(original, count, alignment)
    }

    /// Free a UE-allocated pointer via `FMemory::Free` (`0x00fc0360`).
    ///
    /// # Safety
    /// `original` must be null or previously allocated by UE's `FMemory`.
    pub unsafe fn free(&self, original: *mut c_void) {
        if original.is_null() || self.free_addr == 0 {
            return;
        }
        type FnFree = unsafe extern "C" fn(*mut c_void);
        let f: FnFree = core::mem::transmute(self.free_addr);
        f(original);
    }

    /// Grow a UE `TArray<T>` capacity to at least `min_cap` elements using `FMemory::Realloc`.
    ///
    /// # Safety
    /// `arr` must be a valid game-thread UE `TArray<T>` whose elements are trivially relocatable.
    pub unsafe fn tarray_reserve<T>(&self, arr: &mut TArray<T>, min_cap: i32) -> Result<(), String> {
        if min_cap <= arr.max {
            return Ok(());
        }
        let new_max = (arr.max.max(4) * 2).max(min_cap);
        let byte_size = (new_max as usize)
            .checked_mul(size_of::<T>())
            .ok_or_else(|| "TArray byte size overflow".to_string())?;
        let new_ptr = self.realloc(
            arr.data as *mut c_void,
            byte_size,
            core::mem::align_of::<T>() as u32,
        ) as *mut T;
        if new_ptr.is_null() {
            return Err("FMemory::Realloc returned null".to_string());
        }
        arr.data = new_ptr;
        arr.max = new_max;
        Ok(())
    }

    /// Append `value` to a UE `TArray<T>`, reallocating with `FMemory::Realloc` if full.
    ///
    /// # Safety
    /// `arr` must be a valid game-thread UE `TArray<T>` with trivially movable `T`.
    pub unsafe fn tarray_push<T>(&self, arr: &mut TArray<T>, value: T) -> Result<(), String> {
        let next_num = arr.num.checked_add(1).ok_or_else(|| "TArray len overflow".to_string())?;
        if next_num > arr.max {
            self.tarray_reserve(arr, next_num)?;
        }
        core::ptr::write(arr.data.add(arr.num as usize), value);
        arr.num = next_num;
        Ok(())
    }
}

/// RAII wrapper for a UE `FString` backed by `FMemory::Malloc`/`Free`.
pub struct UeFString {
    mem: FMemory,
    inner: FString,
}

impl UeFString {
    /// Allocate a UE-compatible UTF-16LE `FString` from a Rust `&str`.
    ///
    /// # Safety
    /// Must be called on the UE game thread after `GMalloc` is initialized.
    pub unsafe fn from_str(mem: FMemory, s: &str) -> Result<Self, String> {
        if s.is_empty() {
            return Ok(Self { mem, inner: FString::default() });
        }
        let mut units: Vec<u16> = s.encode_utf16().collect();
        units.push(0);
        let bytes = units.len() * size_of::<u16>();
        let ptr = mem.malloc(bytes, 2) as *mut u16;
        if ptr.is_null() {
            return Err("FMemory::Malloc failed for UeFString".to_string());
        }
        core::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
        Ok(Self {
            mem,
            inner: FString {
                data: TArray {
                    data: ptr,
                    num: units.len() as i32,
                    max: units.len() as i32,
                },
            },
        })
    }

    /// Take ownership of an `FString` returned by UE (e.g. `FName::ToString`).
    pub const fn from_raw(mem: FMemory, inner: FString) -> Self {
        Self { mem, inner }
    }

    #[inline]
    pub const fn as_raw(&self) -> &FString {
        &self.inner
    }

    #[inline]
    pub fn as_raw_mut(&mut self) -> &mut FString {
        &mut self.inner
    }

    /// Convert to a Rust `String`.
    pub fn to_rust_string(&self) -> String {
        unsafe { self.inner.to_rust_string() }
    }
}

impl Drop for UeFString {
    fn drop(&mut self) {
        if !self.inner.data.data.is_null() {
            unsafe {
                self.mem.free(self.inner.data.data as *mut c_void);
            }
            self.inner.data = TArray::default();
        }
    }
}
