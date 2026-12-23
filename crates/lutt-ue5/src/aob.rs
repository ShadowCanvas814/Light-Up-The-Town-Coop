//! Single-pass wildcard AOB scanner, PE64 `.text` locator, and `EngineGlobals` resolver.

use crate::aob_table::{AobSpec, ResolveMode, SymbolSlot, VERIFIED_AOBS};
use crate::memory::is_readable_range;
use crate::uobject::{
    FUObjectArray, UOBJECT_PROCESS_EVENT_VTABLE_OFFSET, UOBJECT_PROCESS_EVENT_VTABLE_SLOT,
    UOBJECT_VTABLE_RVA,
};
use core::mem::size_of;
use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_NT_HEADERS64, IMAGE_SECTION_HEADER};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{
    IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_NT_SIGNATURE,
};

/// Result entry for a single scanned symbol.
#[derive(Debug, Clone)]
pub struct AobEntry {
    pub name: &'static str,
    pub matched_aob: bool,
    pub expected_rva: usize,
    pub resolved_rva: usize,
    pub va: usize,
    pub exact_rva_match: bool,
}

/// Summary report produced by `scan_all_symbols` or `scan_pe_bytes`.
#[derive(Debug, Clone)]
pub struct AobReport {
    pub total: usize,
    pub hits: usize,
    pub misses: Vec<&'static str>,
    pub entries: Vec<AobEntry>,
    pub process_event_vtable_match: Option<bool>,
}

/// Returns `true` if `name` identifies a critical UE5 core symbol whose AOB miss must fail closed.
pub fn is_critical_symbol_name(name: &str) -> bool {
    matches!(
        name,
        "UObject::ProcessEvent"
            | "ProcessEvent"
            | "UGameEngine::Tick"
            | "GUObjectArray"
            | "FNamePool"
            | "GNames"
            | "GWorld"
            | "GMalloc"
    ) || name.starts_with("StaticFindObject")
}

impl AobReport {
    /// Returns the subset of missed symbols that are critical for core hook/reflection safety
    /// (`ProcessEvent`, `UGameEngine::Tick`, `GUObjectArray`, `FNamePool`/`GNames`, `GWorld`,
    /// `GMalloc`, and `StaticFindObject*`).
    pub fn critical_misses(&self) -> Vec<&'static str> {
        self.misses
            .iter()
            .copied()
            .filter(|name| is_critical_symbol_name(name))
            .collect()
    }
}

/// Resolved virtual addresses for all UE 5.4.4 Shipping globals and functions (`01` + `04`).
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineGlobals {
    pub image_base: usize,
    pub image_size: usize,
    // Core data globals
    pub guobject_array: usize,
    pub fname_pool: usize,
    pub b_name_pool_init: usize,
    pub gworld: usize,
    pub gworld_alt: usize,
    pub gengine: usize,
    pub gmalloc: usize,
    // Core engine functions
    pub process_event: usize,
    pub static_find_object_fast: usize,
    pub static_find_object_fast_safe: usize,
    pub static_find_object_fast_internal: usize,
    pub static_find_object: usize,
    pub static_load_object: usize,
    pub static_load_class: usize,
    pub static_construct_object_internal: usize,
    pub fstatic_construct_object_params_ctor: usize,
    pub static_allocate_object: usize,
    pub fmemory_malloc: usize,
    pub fmemory_realloc: usize,
    pub fmemory_free: usize,
    pub fname_to_string: usize,
    pub fname_ctor_wchar: usize,
    pub uworld_spawn_actor_vec_rot: usize,
    pub uworld_spawn_actor_transform: usize,
    pub factor_spawn_parameters_ctor: usize,
    pub ugameengine_tick: usize,
    pub uworld_get_net_mode: usize,
    // Input, CommonUI, and rendering functions
    pub common_input_set_gamepad_input_type: usize,
    pub common_input_set_current_input_type: usize,
    pub common_input_broadcast_input_method_changed: usize,
    pub common_ui_get_icon_for_enhanced_input_action: usize,
    pub common_ui_exec_get_input_action_button_icon: usize,
    pub common_ui_exec_get_enhanced_input_action_button_icon: usize,
    pub common_action_widget_set_enhanced_input_action: usize,
    pub common_action_widget_set_input_action: usize,
    pub enhanced_input_exec_request_rebuild_control_mappings: usize,
    pub input_mapping_context_exec_unmap_key: usize,
    pub kismet_exec_import_buffer_as_texture2d: usize,
}

impl EngineGlobals {
    fn assign(&mut self, slot: SymbolSlot, va: usize) {
        match slot {
            SymbolSlot::GUObjectArray => self.guobject_array = va,
            SymbolSlot::FNamePool => self.fname_pool = va,
            SymbolSlot::BNamePoolInit => self.b_name_pool_init = va,
            SymbolSlot::GWorld => self.gworld = va,
            SymbolSlot::GWorldAlt => self.gworld_alt = va,
            SymbolSlot::GEngine => self.gengine = va,
            SymbolSlot::GMalloc => self.gmalloc = va,
            SymbolSlot::ProcessEvent => self.process_event = va,
            SymbolSlot::StaticFindObjectFast => self.static_find_object_fast = va,
            SymbolSlot::StaticFindObjectFastSafe => self.static_find_object_fast_safe = va,
            SymbolSlot::StaticFindObjectFastInternal => self.static_find_object_fast_internal = va,
            SymbolSlot::StaticFindObject => self.static_find_object = va,
            SymbolSlot::StaticLoadObject => self.static_load_object = va,
            SymbolSlot::StaticLoadClass => self.static_load_class = va,
            SymbolSlot::StaticConstructObjectInternal => self.static_construct_object_internal = va,
            SymbolSlot::FStaticConstructObjectParamsCtor => self.fstatic_construct_object_params_ctor = va,
            SymbolSlot::StaticAllocateObject => self.static_allocate_object = va,
            SymbolSlot::FMemoryMalloc => self.fmemory_malloc = va,
            SymbolSlot::FMemoryRealloc => self.fmemory_realloc = va,
            SymbolSlot::FMemoryFree => self.fmemory_free = va,
            SymbolSlot::FNameToString => self.fname_to_string = va,
            SymbolSlot::FNameCtorWchar => self.fname_ctor_wchar = va,
            SymbolSlot::UWorldSpawnActorVecRot => self.uworld_spawn_actor_vec_rot = va,
            SymbolSlot::UWorldSpawnActorTransform => self.uworld_spawn_actor_transform = va,
            SymbolSlot::FActorSpawnParametersCtor => self.factor_spawn_parameters_ctor = va,
            SymbolSlot::UGameEngineTick => self.ugameengine_tick = va,
            SymbolSlot::UWorldGetNetMode => self.uworld_get_net_mode = va,
            SymbolSlot::CommonInputSetGamepadInputType => self.common_input_set_gamepad_input_type = va,
            SymbolSlot::CommonInputSetCurrentInputType => self.common_input_set_current_input_type = va,
            SymbolSlot::CommonInputBroadcastInputMethodChanged => self.common_input_broadcast_input_method_changed = va,
            SymbolSlot::CommonUiGetIconForEnhancedInputAction => self.common_ui_get_icon_for_enhanced_input_action = va,
            SymbolSlot::CommonUiExecGetInputActionButtonIcon => self.common_ui_exec_get_input_action_button_icon = va,
            SymbolSlot::CommonUiExecGetEnhancedInputActionButtonIcon => self.common_ui_exec_get_enhanced_input_action_button_icon = va,
            SymbolSlot::CommonActionWidgetSetEnhancedInputAction => self.common_action_widget_set_enhanced_input_action = va,
            SymbolSlot::CommonActionWidgetSetInputAction => self.common_action_widget_set_input_action = va,
            SymbolSlot::EnhancedInputExecRequestRebuildControlMappings => self.enhanced_input_exec_request_rebuild_control_mappings = va,
            SymbolSlot::InputMappingContextExecUnmapKey => self.input_mapping_context_exec_unmap_key = va,
            SymbolSlot::KismetExecImportBufferAsTexture2D => self.kismet_exec_import_buffer_as_texture2d = va,
        }
    }
}

/// Parsed wildcard AOB pattern (`None` = wildcard `??`).
pub fn parse_pattern(pattern: &str) -> Result<Vec<Option<u8>>, String> {
    let mut out = Vec::new();
    for tok in pattern.split_whitespace() {
        if tok == "?" || tok == "??" {
            out.push(None);
        } else {
            let b = u8::from_str_radix(tok, 16)
                .map_err(|_| format!("invalid hex byte '{tok}' in pattern"))?;
            out.push(Some(b));
        }
    }
    if out.is_empty() {
        return Err("empty AOB pattern".to_string());
    }
    Ok(out)
}

#[inline]
fn matches_at(haystack: &[u8], pos: usize, pat: &[Option<u8>]) -> bool {
    if pos + pat.len() > haystack.len() {
        return false;
    }
    let slice = &haystack[pos..pos + pat.len()];
    for (&b, &p) in slice.iter().zip(pat.iter()) {
        if let Some(expected) = p {
            if b != expected {
                return false;
            }
        }
    }
    true
}

/// Scan a `.text` buffer once for all `specs`, recording up to 2 matches per spec (for 1/1 uniqueness).
pub fn scan_specs_in_text(
    image_base: usize,
    image_size: usize,
    text_rva: usize,
    text_bytes: &[u8],
    specs: &[AobSpec],
) -> Result<(EngineGlobals, AobReport), String> {
    let parsed: Vec<Vec<Option<u8>>> = specs
        .iter()
        .map(|s| parse_pattern(s.pattern))
        .collect::<Result<Vec<_>, _>>()?;

    // Build 65,536-entry u16 prefix dispatch table for O(1) fast skip on 99.7% of `.text`.
    let mut buckets: Vec<Vec<usize>> = Vec::new();
    let mut prefix_table = vec![0u16; 65536];
    let mut wildcard_prefix_specs: Vec<usize> = Vec::new();

    for (idx, pat) in parsed.iter().enumerate() {
        if pat.len() >= 2 {
            if let (Some(b0), Some(b1)) = (pat[0], pat[1]) {
                let key = u16::from_le_bytes([b0, b1]) as usize;
                if prefix_table[key] == 0 {
                    buckets.push(vec![idx]);
                    prefix_table[key] = buckets.len() as u16;
                } else {
                    buckets[(prefix_table[key] - 1) as usize].push(idx);
                }
                continue;
            }
        }
        wildcard_prefix_specs.push(idx);
    }

    let mut first_match: Vec<Option<usize>> = vec![None; specs.len()];
    let mut match_count: Vec<u32> = vec![0; specs.len()];

    if text_bytes.len() >= 2 {
        let last = text_bytes.len() - 1;
        for i in 0..last {
            let key = u16::from_le_bytes([text_bytes[i], text_bytes[i + 1]]) as usize;
            let bucket_id = prefix_table[key];
            if bucket_id != 0 {
                for &si in &buckets[(bucket_id - 1) as usize] {
                    if match_count[si] < 2 && matches_at(text_bytes, i, &parsed[si]) {
                        if first_match[si].is_none() {
                            first_match[si] = Some(i);
                        }
                        match_count[si] += 1;
                    }
                }
            }
        }
    }
    for &si in &wildcard_prefix_specs {
        for i in 0..text_bytes.len() {
            if match_count[si] < 2 && matches_at(text_bytes, i, &parsed[si]) {
                if first_match[si].is_none() {
                    first_match[si] = Some(i);
                }
                match_count[si] += 1;
            }
        }
    }

    let mut globals = EngineGlobals { image_base, image_size, ..Default::default() };
    let mut entries = Vec::with_capacity(specs.len());
    let mut misses = Vec::new();
    let mut hits = 0usize;

    for (si, spec) in specs.iter().enumerate() {
        let unique_off = if match_count[si] == 1 { first_match[si] } else { None };
        let resolved_opt = unique_off
            .and_then(|off| resolve_match_rva(text_rva, text_bytes, off, spec.mode))
            .filter(|&rva| rva != 0 && (image_size == 0 || rva < image_size));

        let (matched_aob, resolved_rva, va) = match resolved_opt {
            Some(rva) => {
                hits += 1;
                (true, rva, image_base.wrapping_add(rva))
            }
            None => {
                // Fail closed on AOB miss instead of falling back to a hardcoded expected_rva.
                misses.push(spec.name);
                (false, 0, 0)
            }
        };

        let exact_rva_match = matched_aob && resolved_rva == spec.expected_rva;
        globals.assign(spec.slot, va);
        entries.push(AobEntry {
            name: spec.name,
            matched_aob,
            expected_rva: spec.expected_rva,
            resolved_rva,
            va,
            exact_rva_match,
        });
    }

    Ok((
        globals,
        AobReport {
            total: specs.len(),
            hits,
            misses,
            entries,
            process_event_vtable_match: None,
        },
    ))
}

fn resolve_match_rva(text_rva: usize, text_bytes: &[u8], off: usize, mode: ResolveMode) -> Option<usize> {
    let match_rva = text_rva.checked_add(off)?;
    match mode {
        ResolveMode::Direct(delta) => match_rva.checked_add_signed(delta),
        ResolveMode::RipRelative { rip_off, disp_off, insn_len } => {
            let disp_pos = off.checked_add(disp_off)?;
            let disp_end = disp_pos.checked_add(4)?;
            if disp_end > text_bytes.len() {
                return None;
            }
            let disp = i32::from_le_bytes(text_bytes[disp_pos..disp_end].try_into().ok()?) as isize;
            let next_rva = match_rva.checked_add(rip_off)?.checked_add(insn_len)?;
            next_rva.checked_add_signed(disp)
        }
    }
}

/// Scan the current process main executable's `.text` section for all verified UE 5.4.4 symbols.
pub fn scan_all_symbols() -> Result<(EngineGlobals, AobReport), String> {
    let base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
    if base == 0 {
        return Err("GetModuleHandleW(NULL) returned 0".to_string());
    }
    let (image_size, text_rva, text_len) = unsafe { locate_live_text_section(base)? };
    let text_bytes = unsafe { core::slice::from_raw_parts((base + text_rva) as *const u8, text_len) };
    let (globals, mut report) = scan_specs_in_text(base, image_size, text_rva, text_bytes, VERIFIED_AOBS)?;
    report.process_event_vtable_match = unsafe { verify_live_process_event_vtable(&globals) };
    Ok((globals, report))
}

unsafe fn locate_live_text_section(base: usize) -> Result<(usize, usize, usize), String> {
    let dos = &*(base as *const IMAGE_DOS_HEADER);
    if dos.e_magic != IMAGE_DOS_SIGNATURE {
        return Err("invalid DOS signature".to_string());
    }
    let nt = &*((base + dos.e_lfanew as usize) as *const IMAGE_NT_HEADERS64);
    if nt.Signature != IMAGE_NT_SIGNATURE {
        return Err("invalid NT signature".to_string());
    }
    let image_size = nt.OptionalHeader.SizeOfImage as usize;
    let num_sections = nt.FileHeader.NumberOfSections as usize;
    let sec_base = (base
        + dos.e_lfanew as usize
        + size_of::<u32>()
        + size_of::<windows_sys::Win32::System::Diagnostics::Debug::IMAGE_FILE_HEADER>()
        + nt.FileHeader.SizeOfOptionalHeader as usize) as *const IMAGE_SECTION_HEADER;

    for i in 0..num_sections {
        let sec = &*sec_base.add(i);
        let name = core::str::from_utf8(&sec.Name)
            .unwrap_or("")
            .trim_end_matches('\0');
        if name == ".text" {
            let va = sec.VirtualAddress as usize;
            let sz = (sec.Misc.VirtualSize as usize).max(sec.SizeOfRawData as usize);
            let clamped = sz.min(image_size.saturating_sub(va));
            return Ok((image_size, va, clamped));
        }
    }
    Err(".text section not found in PE headers".to_string())
}

unsafe fn verify_live_process_event_vtable(g: &EngineGlobals) -> Option<bool> {
    if g.process_event == 0 {
        return Some(false);
    }
    let static_slot = g.image_base.checked_add(UOBJECT_VTABLE_RVA)?.checked_add(UOBJECT_PROCESS_EVENT_VTABLE_OFFSET)?;
    if static_slot + size_of::<usize>() <= g.image_base.saturating_add(g.image_size)
        && is_readable_range(static_slot, size_of::<usize>())
    {
        let fn_ptr = *(static_slot as *const usize);
        if fn_ptr == g.process_event {
            return Some(true);
        }
    }
    // Fallback: inspect live GUObjectArray objects if initialized.
    if g.guobject_array != 0 && is_readable_range(g.guobject_array, size_of::<FUObjectArray>()) {
        let arr = &*(g.guobject_array as *const FUObjectArray);
        let count = arr.num_elements().clamp(0, 64);
        for idx in 0..count {
            if let Some(obj) = arr.get_object(idx) {
                let vt = (*obj).vtable as usize;
                let slot_addr = vt.wrapping_add(UOBJECT_PROCESS_EVENT_VTABLE_SLOT * size_of::<usize>());
                if vt >= g.image_base
                    && slot_addr + size_of::<usize>() <= g.image_base.saturating_add(g.image_size)
                    && is_readable_range(slot_addr, size_of::<usize>())
                {
                    return Some(*(slot_addr as *const usize) == g.process_event);
                }
            }
        }
    }
    None
}

/// Offline PE64 file scanner (read-only) for verifying all AOBs + static vtable slot against an `.exe` on disk.
pub fn scan_pe_bytes(pe_bytes: &[u8]) -> Result<(EngineGlobals, AobReport), String> {
    if pe_bytes.len() < 0x400 {
        return Err("PE buffer too small".to_string());
    }
    if u16::from_le_bytes([pe_bytes[0], pe_bytes[1]]) != IMAGE_DOS_SIGNATURE {
        return Err("invalid DOS signature".to_string());
    }
    let lfanew = u32::from_le_bytes(pe_bytes[0x3C..0x40].try_into().unwrap()) as usize;
    if lfanew + 0x108 > pe_bytes.len() {
        return Err("truncated NT headers".to_string());
    }
    if u32::from_le_bytes(pe_bytes[lfanew..lfanew + 4].try_into().unwrap()) != IMAGE_NT_SIGNATURE {
        return Err("invalid NT signature".to_string());
    }
    let num_sec = u16::from_le_bytes(pe_bytes[lfanew + 6..lfanew + 8].try_into().unwrap()) as usize;
    let opt_sz = u16::from_le_bytes(pe_bytes[lfanew + 20..lfanew + 22].try_into().unwrap()) as usize;
    let image_base = u64::from_le_bytes(pe_bytes[lfanew + 24 + 24..lfanew + 24 + 32].try_into().unwrap()) as usize;
    let image_size = u32::from_le_bytes(pe_bytes[lfanew + 24 + 56..lfanew + 24 + 60].try_into().unwrap()) as usize;
    let sec_off = lfanew + 24 + opt_sz;

    let mut sections = Vec::with_capacity(num_sec);
    let mut text_info = None;
    for i in 0..num_sec {
        let o = sec_off + i * 40;
        if o + 40 > pe_bytes.len() {
            return Err("truncated section header".to_string());
        }
        let name = core::str::from_utf8(&pe_bytes[o..o + 8]).unwrap_or("").trim_end_matches('\0');
        let vsize = u32::from_le_bytes(pe_bytes[o + 8..o + 12].try_into().unwrap()) as usize;
        let vaddr = u32::from_le_bytes(pe_bytes[o + 12..o + 16].try_into().unwrap()) as usize;
        let rsize = u32::from_le_bytes(pe_bytes[o + 16..o + 20].try_into().unwrap()) as usize;
        let rptr = u32::from_le_bytes(pe_bytes[o + 20..o + 24].try_into().unwrap()) as usize;
        sections.push((vaddr, vsize, rptr, rsize));
        if name == ".text" {
            let end = rptr.saturating_add(rsize).min(pe_bytes.len());
            text_info = Some((vaddr, &pe_bytes[rptr..end]));
        }
    }
    let (text_rva, text_slice) = text_info.ok_or_else(|| ".text section missing".to_string())?;
    let (globals, mut report) = scan_specs_in_text(image_base, image_size, text_rva, text_slice, VERIFIED_AOBS)?;

    // Offline self-check of UObject vtable slot 0x4D (+0x268) in `.rdata`.
    let slot_rva = UOBJECT_VTABLE_RVA + UOBJECT_PROCESS_EVENT_VTABLE_OFFSET;
    for &(va, vs, rp, rs) in &sections {
        if slot_rva >= va && slot_rva + 8 <= va + vs.max(rs) {
            let file_off = rp + (slot_rva - va);
            if file_off + 8 <= pe_bytes.len() {
                let raw_va = u64::from_le_bytes(pe_bytes[file_off..file_off + 8].try_into().unwrap()) as usize;
                report.process_event_vtable_match = Some(globals.process_event != 0 && raw_va == globals.process_event);
            }
            break;
        }
    }

    Ok((globals, report))
}
