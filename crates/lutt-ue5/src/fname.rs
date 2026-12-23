//! UE 5.4.4 Shipping `FNamePool` (`0x0840b100`), `FNameEntry` decoding, and `FName` lookup/creation.

use crate::aob::EngineGlobals;
use crate::const_assert;
use crate::memory::is_readable_range;
use crate::types::{EFindName, FName, FRWLock, FString};
use core::mem::{offset_of, size_of};

/// Number of block pointers in UE 5.4 `FNameEntryAllocator::Blocks`.
pub const FNAME_MAX_BLOCKS: usize = 8192;
/// Stride in bytes per FNameEntry offset unit (`FNameBlockOffsetBits = 16`, 2-byte aligned).
pub const FNAME_STRIDE: usize = 2;

/// `FNameEntryHeader` (`uint16` at `FNameEntry + 0x00`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FNameEntryHeader {
    pub raw: u16,
}

impl FNameEntryHeader {
    #[inline]
    pub const fn is_wide(self) -> bool {
        (self.raw & 1) != 0
    }

    #[inline]
    pub const fn lowercase_probe_hash(self) -> u16 {
        (self.raw >> 1) & 0x1F
    }

    #[inline]
    pub const fn len(self) -> usize {
        (self.raw >> 6) as usize
    }

    #[inline]
    pub const fn pack(is_wide: bool, probe_hash: u16, len: usize) -> Self {
        let w = if is_wide { 1u16 } else { 0u16 };
        let h = (probe_hash & 0x1F) << 1;
        let l = ((len as u16) & 0x03FF) << 6;
        Self { raw: w | h | l }
    }
}

/// Header of a variable-length `FNameEntry` inside an `FNamePool` block.
#[repr(C)]
pub struct FNameEntry {
    pub header: FNameEntryHeader,
}

impl FNameEntry {
    /// Decode the string payload (ANSI or UTF-16LE, NOT null-terminated) at `+0x02`.
    ///
    /// # Safety
    /// `self` must point to a valid `FNameEntry` inside an initialized `FNamePool` block.
    pub unsafe fn decode_base_name(&self) -> String {
        let len = self.header.len();
        if len == 0 {
            return String::new();
        }
        let payload = (self as *const FNameEntry as *const u8).add(size_of::<FNameEntryHeader>());
        if self.header.is_wide() {
            let mut units = Vec::with_capacity(len);
            for i in 0..len {
                let lo = *payload.add(i * 2);
                let hi = *payload.add(i * 2 + 1);
                units.push(u16::from_le_bytes([lo, hi]));
            }
            String::from_utf16_lossy(&units)
        } else {
            let bytes = core::slice::from_raw_parts(payload, len);
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

/// Global `FNamePool` (`NamePoolData = 0x0840b100`).
#[repr(C)]
pub struct FNamePool {
    pub lock: FRWLock,
    pub current_block: u32,
    pub current_byte_cursor: u32,
    pub blocks: [*mut u8; FNAME_MAX_BLOCKS],
}

impl FNamePool {
    /// Resolve `ComparisonIndex` to its `FNameEntry` pointer without allocating an `FString`.
    ///
    /// # Safety
    /// `self` must point to an initialized UE `FNamePool`.
    pub unsafe fn get_entry(&self, comparison_index: u32) -> Option<&FNameEntry> {
        let block_idx = (comparison_index >> 16) as usize;
        let offset = (comparison_index & 0xFFFF) as usize;
        if block_idx >= FNAME_MAX_BLOCKS || block_idx > self.current_block as usize {
            return None;
        }
        let block_ptr = self.blocks[block_idx];
        if block_ptr.is_null() {
            return None;
        }
        let entry_ptr = block_ptr.add(offset * FNAME_STRIDE) as *const FNameEntry;
        Some(&*entry_ptr)
    }

    /// Decode an `FName` (`ComparisonIndex` + optional `Number > 0` `_{N-1}` suffix) into a Rust `String`.
    ///
    /// # Safety
    /// `self` must point to an initialized UE `FNamePool`.
    pub unsafe fn resolve_name(&self, name: FName) -> Option<String> {
        let entry = self.get_entry(name.comparison_index)?;
        let mut s = entry.decode_base_name();
        if name.number > 0 {
            use core::fmt::Write;
            let _ = write!(s, "_{}", name.number - 1);
        }
        Some(s)
    }
}

/// Check `bNamePoolInitialized` (`0x083dedde`) safely.
pub fn is_name_pool_initialized(g: &EngineGlobals) -> bool {
    if g.b_name_pool_init == 0 || !is_readable_range(g.b_name_pool_init, 1) {
        return false;
    }
    unsafe { *(g.b_name_pool_init as *const u8) != 0 }
}

/// Borrow the live global `FNamePool` if initialized.
///
/// # Safety
/// Must only be called inside the target UE 5.4.4 process after `scan_all_symbols`.
pub unsafe fn global_name_pool(g: &EngineGlobals) -> Option<&'static FNamePool> {
    if !is_name_pool_initialized(g) || g.fname_pool == 0 {
        return None;
    }
    if !is_readable_range(g.fname_pool, 0x20) {
        return None;
    }
    Some(&*(g.fname_pool as *const FNamePool))
}

/// Construct or look up an `FName` via UE's `FName::FName(const wchar_t*, EFindName)` (`0x010e2080`).
///
/// # Safety
/// Must be called on the UE game thread after `bNamePoolInitialized == true`.
pub unsafe fn fname_from_str(g: &EngineGlobals, name: &str, mode: EFindName) -> Result<FName, String> {
    if g.fname_ctor_wchar == 0 {
        return Err("FName::FName(wchar_t*, EFindName) address is 0".to_string());
    }
    if !is_name_pool_initialized(g) {
        return Err("FNamePool is not initialized yet".to_string());
    }
    type FnCtor = unsafe extern "C" fn(*mut FName, *const u16, u32) -> *mut FName;
    let ctor: FnCtor = core::mem::transmute(g.fname_ctor_wchar);
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0);
    let mut out = FName::NONE;
    ctor(&mut out, wide.as_ptr(), mode as u32);
    Ok(out)
}

/// Call UE's native `FName::ToString(const FName*, FString*)` (`0x01100680`).
/// Note: caller must free the returned `FString` buffer via `memory::fmemory_free`!
///
/// # Safety
/// Must be called on the UE game thread after `bNamePoolInitialized == true`.
pub unsafe fn fname_to_ue_fstring(g: &EngineGlobals, name: &FName) -> Result<FString, String> {
    if g.fname_to_string == 0 {
        return Err("FName::ToString address is 0".to_string());
    }
    type FnToString = unsafe extern "C" fn(*const FName, *mut FString);
    let func: FnToString = core::mem::transmute(g.fname_to_string);
    let mut out = FString::default();
    func(name as *const FName, &mut out);
    Ok(out)
}

const_assert!(size_of::<FNameEntryHeader>() == 0x02);
const_assert!(offset_of!(FNamePool, lock) == 0x00);
const_assert!(offset_of!(FNamePool, current_block) == 0x08);
const_assert!(offset_of!(FNamePool, current_byte_cursor) == 0x0C);
const_assert!(offset_of!(FNamePool, blocks) == 0x10);
