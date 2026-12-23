# Verified Engine Offsets, 1/1 AOBs & Binary Layouts - *Light Up The Town* (UE 5.4.4)

> Reference offsets, struct layouts, and AOB signatures verified statically against `LightUpTheTown-Win64-Shipping.exe` (UE 5.4.4).
> All AOB patterns were exhaustively verified against all `107,000,320` bytes of `.text` to match **exactly 1/1** with RIP-relative `disp32` and relative `call`/`jmp` targets wildcarded (`??`).

## 1. Binary Fingerprint

| Property | Verified Value |
|---|---|
| Target Executable | `LightUpTheTown\Binaries\Win64\LightUpTheTown-Win64-Shipping.exe` |
| Steam AppID / BuildID | `3419910` / `v1.2.1` (`27616768`, compatible with `v1.2.0` `27239059`, identical engine binary) |
| Engine Version | Unreal Engine `5.4.4-35576357` (`++UE5+Release-5.4`, Win64 Shipping, MSVC x64, `/GR-`) |
| File Size | `145,868,288` bytes |
| SHA-256 | `961dc5b66f0c727fc080dc4c24acbe4e25ea232e184aa45d4fd08f9e70a1029c` |
| PE CheckSum | `0x08b263fa` |
| `ImageBase` / `SizeOfImage` / `EP` | `0x140000000` / `0x8ece000` / `0x64de150` (`TimeDateStamp 0xb49003d9`) |
| Sections | `.text` VA `0x1000` (`107.0 MB`), `.rdata` VA `0x660c000`, `.data` VA `0x8209000`, `.pdata` VA `0x8737000` |
| Allocator / LWC / FName | `FMallocBinned2`, LWC `f64` (`FVector`/`FRotator`=24B, `FTransform`=96B), `WITH_CASE_PRESERVING_NAME=0` (`sizeof(FName)=8`) |
| Proxy DLL Slot | `winhttp.dll` (`70/70` named exports, `0` unnamed ordinals, `2` cold static imports in Shipping EXE) |
| Steamworks Runtime | `Engine\Binaries\ThirdParty\Steamworks\Steamv157\Win64\steam_api64.dll` (delay-loaded, SDK v157, 1,059 exports, AppID `3419910`; resolved dynamically via `GetProcAddress`, no hooks or static link) |

---

## 2. Core Global Data Pointers (RIP-Relative Extraction)

Formula: `target_va = match_va + rip_off + insn_len + *(i32*)(match_va + disp_off)`

| Symbol | Target RVA | Match RVA | RIP Extraction | Verified 1/1 AOB Signature |
|---|---:|---:|---|---|
| `GUObjectArray` | `0x084c1ed0` | `0x012e7af1` | `rip_off=+0x4, disp=+0x7, len=7` | `8B 44 24 60 48 8D 0D ?? ?? ?? ?? 44 8B CE 89 44 24 20 48 8B D7` |
| `FNamePool` (`NamePoolData`) | `0x0840b100` | `0x011006a1` | `rip_off=+0x9, disp=+0xc, len=7` | `80 3D ?? ?? ?? ?? 00 74 09 4C 8D 05 ?? ?? ?? ?? EB 16 48 8D 0D ?? ?? ?? ??` |
| `bNamePoolInitialized` | `0x083dedde` | `0x011006a1` | `rip_off=+0x0, disp=+0x2, len=7` | *(extracted from first instruction of `FNamePool` AOB above)* |
| `GWorld` (`UWorldProxy`) | `0x08642030` | `0x03d1b202` | `rip_off=+0x7, disp=+0xa, len=7` | `48 89 9F 00 02 00 00 48 39 3D ?? ?? ?? ?? 75 07 48 89 1D ?? ?? ?? ??` |
| `GWorld` *(alt: `UGameEngine::Tick`)* | `0x08642030` | `0x03648b61` | `rip_off=+0x8, disp=+0xb, len=7` | `49 8B 9C 24 A8 0F 00 00 48 8B 05 ?? ?? ?? ?? 4C 8B C3 49 8B 08` |
| `GEngine` (`UEngine*`) | `0x0863ec58` | `0x0363fd0e` | `rip_off=+0x8, disp=+0xb, len=7` | `48 8B CE E8 ?? ?? ?? ?? 48 8B 0D ?? ?? ?? ?? 48 8B D0 48 8B F8` |
| `GMalloc` (`FMalloc*`) | `0x083a8fc0` | `0x00fc0360` | `rip_off=+0xd, disp=+0x10, len=7` | `48 85 C9 74 2E 53 48 83 EC 20 48 8B D9 48 8B 0D ?? ?? ?? ??` |

---

## 3. Core Engine Function RVAs & 1/1 AOBs

| Symbol | Entry RVA | Calling / VTable Notes | Verified 1/1 AOB Signature |
|---|---:|---|---|
| `UObject::ProcessEvent` | `0x012d0920` | `UObject` vtable `0x6694ca0` slot `0x4D` (`+0x268`); `(UObject*, UFunction*, void*)` | `40 55 56 57 41 54 41 55 41 56 41 57 48 81 EC 10 01 00 00 48 8D 6C 24 30` |
| `StaticFindObjectFast` | `0x012fe7f0` | `(UClass*, UObject* Outer, FName, bool bExact, EObjectFlags, EInternalObjectFlags)` | `48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 48 83 EC 30 48 8B E9 41 0F B6 F9` |
| `StaticFindObjectFastSafe` | `0x012fe880` | Returns `nullptr` instead of fatal-checking during GC/Save | `48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 48 89 7C 24 20 41 56 48 83 EC 30 48 8B E9 41 0F B6 F9` |
| `StaticFindObjectFastInternal` | `0x0130a4b0` | Match at `0x130a4f5` (`entry = match - 0x45`) | `8B 44 24 78 48 8D 0D ?? ?? ?? ?? 89 44 24 38 4C 8B CB 8B 44 24 70 4C 8B C6` |
| `StaticFindObject` | `0x012fe5d0` | `(UClass*, UObject* Outer, const wchar_t* Name, bool bExactClass)` | `4C 8B DC 49 89 5B 08 49 89 6B 18 56 57 41 56 48 83 EC 60 48 83 FA FF` |
| `StaticLoadObjectInternal` | `0x012fede0` | 8 args (`bAllowReconcile=true, InstancingCtx=null`) | `40 55 53 56 57 41 54 41 55 41 56 41 57 48 8D 6C 24 F9 48 81 EC F8 00 00 00 48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 45 F7 0F B6 45 7F` |
| `StaticLoadClass` | `0x012feab0` | `(UClass* Base, UObject* Outer, const wchar_t* Name, ...)` | `40 55 53 56 57 41 54 41 55 41 56 41 57 48 8D 6C 24 F1 48 81 EC C8 00 00 00 48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 45 FF 8B 7D 77` |
| `StaticConstructObject_Internal` | `0x012fcbb0` | `(const FStaticConstructObjectParameters&)` | `4C 8B DC 49 89 5B 18 49 89 73 20 55 57 41 54 41 56 41 57 49 8D AB 58 FE FF FF` |
| `FStaticConstructObjectParameters::ctor` | `0x012e5bf0` | `(Out*, const UClass*)` | `40 53 48 83 EC 20 48 8B D9 48 89 11 E8 ?? ?? ?? ?? 48 89 43 08` |
| `StaticAllocateObject` | `0x012fc140` | Low-level UObject allocation | `48 8B C4 44 89 48 20 4C 89 40 18 48 89 50 10 55 53 57 48 8D 68 C8` |
| `FMemory::Malloc` | `0x00fcba90` | `(usize Count, u32 Alignment)` (`GMalloc->vtable[+0x28]`) | `48 89 5C 24 08 57 48 83 EC 20 48 8B F9 8B DA 48 8B 0D ?? ?? ?? ?? 48 85 C9 75 0C E8 ?? ?? ?? ??` |
| `FMemory::Realloc` | `0x00fce340` | `(void* Orig, usize Count, u32 Align)` (`GMalloc->vtable[+0x38]`) | `48 89 5C 24 08 48 89 74 24 10 57 48 83 EC 20 48 8B F1 41 8B D8 48 8B 0D ?? ?? ?? ??` |
| `FMemory::Free` | `0x00fc0360` | `(void* Orig)` (`GMalloc->vtable[+0x48]`) | `48 85 C9 74 2E 53 48 83 EC 20 48 8B D9 48 8B 0D ?? ?? ?? ??` |
| `FName::ToString` | `0x01100680` | `(const FName* This, FString* Out)` | `48 89 5C 24 10 48 89 74 24 18 57 48 83 EC 30 83 79 04 00 48 8B FA` |
| `FName::FName(wchar_t*, EFindName)` | `0x010e2080` | `(FName* Out, const wchar_t* Str, EFindName)` | `48 89 5C 24 08 57 48 83 EC 30 48 8B D9 41 8B F8 33 C9 4C 8B DA` |
| `UWorld::SpawnActor` *(Vec/Rot)* | `0x037c7820` | `(UWorld*, UClass*, FVector*, FRotator*, FActorSpawnParameters&)` | `40 53 56 57 48 81 EC B0 00 00 00 48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 84 24 A0 00 00 00 0F 28 0D ?? ?? ?? ??` |
| `UWorld::SpawnActor` *(Transform)* | `0x037c6790` | `(UWorld*, UClass*, FTransform*, FActorSpawnParameters&)` | `40 55 53 56 57 41 54 41 55 41 56 41 57 48 8D AC 24 58 FC FF FF 48 81 EC A8 04 00 00 48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 85 F0 02 00 00` |
| `FActorSpawnParameters::ctor` | `0x03d0ac70` | `(FActorSpawnParameters* Out)` | `33 C0 48 89 01 80 61 32 E0 48 89 41 08 48 89 41 10 48 89 41 18` |
| `UGameEngine::Tick` | `0x03648930` | `(UGameEngine*, f32 DeltaSeconds, bool bIdleMode)` | `40 55 53 57 41 54 41 57 48 8D 6C 24 D0 48 81 EC 30 01 00 00` |
| `UWorld::GetNetMode` | `0x03d22340` | `(const UWorld*) -> ENetMode` | `40 53 48 81 EC 90 00 00 00 48 8B D9 48 8B 49 38 48 85 C9 75 3C` |

---

## 4. Enhanced Input, CommonUI & Rendering Function RVAs & 1/1 AOBs

| Symbol | Entry RVA | Notes / Exec Thunk RVA | Verified 1/1 AOB Signature |
|---|---:|---|---|
| `UCommonInputSubsystem::SetGamepadInputType` | `0x046f7810` | `exec@0x046f8920` | `48 89 5C 24 08 48 89 74 24 10 57 48 83 EC 20 48 8B DA 48 8B F1 E8 ?? ?? ?? ?? 48 8B F8 48 83 B8 10 01 00 00 00` |
| `UCommonInputSubsystem::SetCurrentInputType` | `0x046f7200` | `exec@0x046f87e0` | `48 8B C4 55 57 41 56 41 57 48 8D 68 A1 48 81 EC C8 00 00 00 45 33 F6 44 0F B6 FA 44 89 75 6F 48 8B F9 44 38 B9 90 00 00 00` |
| `UCommonInputSubsystem::BroadcastInputMethodChanged` | `0x046f44e0` | `exec@0x046f84b0` | `41 56 48 83 EC 30 48 8B 01 4C 8B F1 FF 90 88 01 00 00 48 85 C0 0F 84 ?? ?? ?? ?? F6 80 3D 01 00 00 20` |
| `CommonUI::GetIconForEnhancedInputAction` | `0x0472da50` | Forced-platform icon hook | `48 89 5C 24 08 48 89 6C 24 18 56 57 41 56 48 81 EC 30 01 00 00 48 8B F9 49 8B E8 48` |
| `UCommonUILibrary::execGetInputActionButtonIcon` | `0x0475e580` | DataTable prompt hook | `48 89 5C 24 08 48 89 6C 24 18 56 57 41 56 48 81 EC 10 01 00 00 33 FF 4C` |
| `UCommonUILibrary::execGetEnhancedInputActionButtonIcon` | `0x0475e130` | Enhanced prompt hook | `48 89 5C 24 08 48 89 74 24 18 57 48 81 EC F0 00 00 00 33 FF 49 8B F0 48` |
| `UCommonActionWidget::SetEnhancedInputAction` | `0x04759360` | `exec@0x047624e0` | `48 89 5C 24 08 48 89 74 24 18 89 54 24 10 57 48 83 EC 20 8B DA 48 8B F9` |
| `UCommonActionWidget::SetInputAction` | `0x04752660` | `exec@0x04762940` | `48 89 5C 24 08 48 89 74 24 10 48 89 7C 24 18 41 56 48 83 EC 20 4C 8B F2 48 8B F1 BA FF FF FF FF` |
| `IEnhancedInputSubsystem::execRequestRebuildControlMappings` | `0x046d73b0` | Prefer via `ProcessEvent` | `48 89 5C 24 18 56 57 41 56 48 83 EC 20 0F B6 44 24 40 33 FF 24 F9 48 89` |
| `UInputMappingContext::execUnmapKey` | `0x046efa10` | `execMapKey@0x046ef650` | `48 89 5C 24 10 48 89 6C 24 18 56 57 41 56 48 83 EC 40 33 FF 48 8B DA 48` |
| `UKismetRenderingLibrary::execImportBufferAsTexture2D` | `0x0376dfa0` | Runtime PNG -> `UTexture2D*` | `48 89 5C 24 08 48 89 74 24 18 57 48 83 EC 30 33 FF 49 8B F0 48 89 7C 24 48 48 8B DA E8 ?? ?? ?? ?? 48 8B CB 48 39 7B 20 74 10 48 8B 53 18 4C 8D 44 24 48 E8 ?? ?? ?? ?? EB 1C 4C 8B 83 88 00 00 00 48 8D 54 24 48 49 8B 40 18 48 89 83 88 00 00 00 E8 ?? ?? ?? ?? 48 8B CB 48 89 7C 24 20 48 89 7C 24 28` |

---

## 5. Verified UE 5.4.4 Struct Layouts (Assembly & UHT Confirmed)

> **UE 5.4 layout note:** `FFieldVariant` is a single 8-byte tagged pointer (low bit `bIsUObject`), shifting `FField::Next` to `+0x18` and `FProperty::Offset_Internal` to `+0x44` (vs `+0x20` / `+0x4C` in UE 5.0-5.2).

### 5.1 Core Reflection & Object System
- **`UObject` (`sizeof = 0x28`):** `+0x00 VTable`, `+0x08 ObjectFlags (u32)`, `+0x0C InternalIndex (i32)`, `+0x10 ClassPrivate (UClass*)`, `+0x18 NamePrivate (FName, 8B)`, `+0x20 OuterPrivate (UObject*)`.
- **`FUObjectItem` (`sizeof = 0x18`):** `+0x00 Object (UObject*)`, `+0x08 Flags (i32)`, `+0x0C ClusterRootIndex (i32)`, `+0x10 SerialNumber (i32)`, `+0x14 Pad (i32)`.
- **`FUObjectArray` (`GUObjectArray = 0x084c1ed0`):** `+0x00 ObjFirstGCIndex`, `+0x04 ObjLastNonGCIndex`, `+0x08 MaxObjectsNotConsideredByGC`, `+0x0C OpenForDisregardForGC (bool)`, `+0x10 ObjObjects.Objects (FUObjectItem**; chunk=0x10000)`, `+0x18 PreAllocatedObjects`, `+0x20 MaxElements`, `+0x24 NumElements`, `+0x28 MaxChunks`, `+0x2C NumChunks`, `+0x30 ObjObjectsCritical (0x28B)`, `+0x58 ObjAvailableList (TArray<i32>)`.
- **`FName` (`sizeof = 0x08`):** `+0x00 ComparisonIndex (u32: Block=idx>>16, Offset=idx&0xFFFF)`, `+0x04 Number (u32)`.
- **`FNamePool` (`0x0840b100`, `bInit = 0x083dedde`):** `+0x00 Lock (8B)`, `+0x08 CurrentBlock (u32)`, `+0x0C CurrentByteCursor (u32)`, `+0x10 Blocks[8192]` (`EntryPtr = Blocks[idx>>16] + (idx&0xFFFF)*2`).
- **`FNameEntry`:** `+0x00 Header (u16: bIsWide=h&1, Probe=(h>>1)&0x1F, Len=h>>6)`, `+0x02` payload (not NUL-terminated).
- **`UField` (`sizeof = 0x30`):** `+0x28 Next (UField*)`.
- **`UStruct` (`sizeof = 0xB0`):** `+0x30 StructBaseChainArray`, `+0x38 NumStructBasesInChainMinusOne`, `+0x40 SuperStruct`, `+0x48 Children`, `+0x50 ChildProperties (FField*)`, `+0x58 PropertiesSize`, `+0x5C MinAlignment`, `+0x60 Script (TArray<u8>)`, `+0x70 PropertyLink`, `+0x78 RefLink`, `+0x80 DestructorLink`, `+0x88 PostConstructLink`, `+0x90 ScriptAndPropertyObjectReferences`, `+0xA8 UnversionedSchema`.
- **`UClass` (`sizeof = 0x200`):** `+0xB0 ClassConstructor`, `+0xB8 ClassVTableHelperCtorCaller`, `+0xC8 ClassUnique`, `+0xD0 bCooked`, `+0xD4 ClassFlags`, `+0xD8 ClassCastFlags`, `+0xE0 ClassWithin`, `+0xF0 ClassReps`, `+0x100 NetFields`, `+0x110 ClassDefaultObject`, `+0x128 FuncMap (0x50B)`, `+0x178 FuncMapLock`, `+0x180 SuperFuncMap (0x50B)`, `+0x1D0 SuperFuncMapLock`, `+0x1D8 Interfaces`.
- **`UFunction` (`sizeof = 0xE0`):** `+0xB0 FunctionFlags`, `+0xB4 NumParms (u8)`, `+0xB6 ParmsSize (u16)`, `+0xB8 ReturnValueOffset (u16)`, `+0xBA RPCId`, `+0xBC RPCResponseId`, `+0xC0 FirstPropertyToInit`, `+0xC8 EventGraphFunction`, `+0xD0 EventGraphCallOffset`, `+0xD8 Func (FNativeFuncPtr)`.
- **`FField` (`sizeof = 0x30`):** `+0x00 VTable`, `+0x08 ClassPrivate`, `+0x10 Owner (FFieldVariant 8B, ptr & ~1)`, `+0x18 Next (FField*)`, `+0x20 NamePrivate (FName)`, `+0x28 FlagsPrivate (u32)`.
- **`FFieldClass`:** `+0x00 Name (FName)`, `+0x08 Id (u64)`, `+0x10 CastFlags (u64; CASTCLASS_FProperty=0x8000)`, `+0x18 ClassFlags`, `+0x20 SuperClass`.
- **`FProperty` (`sizeof = 0x70`):** `+0x30 ArrayDim`, `+0x34 ElementSize`, `+0x38 PropertyFlags`, `+0x40 RepIndex`, `+0x42 BlueprintReplicationCondition`, `+0x44 Offset_Internal`, `+0x48 PropertyLinkNext`, `+0x50 NextRef`, `+0x58 DestructorLinkNext`, `+0x60 PostConstructLinkNext`, `+0x68 RepNotifyFunc`.
- **`FProperty` Subclasses (`+0x70`):**
  - `FBoolProperty` (`0x78`): `+0x70 FieldSize`, `+0x71 ByteOffset`, `+0x72 ByteMask`, `+0x73 FieldMask` (`0xFF` = native bool).
  - `FObjectPropertyBase`: `+0x70 PropertyClass (UClass*)`.
  - `FStructProperty`: `+0x70 Struct (UScriptStruct*)`.
  - `FArrayProperty` (`0x80`): `+0x70 Inner (FProperty*)`, `+0x78 ArrayFlags`.

### 5.2 Key Engine Class Sizes & Offsets
- `UScriptStruct=0xC0`, `UPackage=0x80`, `UWorld=0x8F8` (`PersistentLevel=+0x30`, `NetDriver=+0x38`), `ULevel=0x318`, `AActor=0x290`, `APawn=0x318`, `ACharacter=0x670`, `APlayerController=0x858`, `UGameInstance=0x1C0`, `UEngine=0x10A0` (`GameViewport=+0xA80`, `WorldList=+0xFA8`, `FWorldContext::ThisCurrentWorld=+0x2C0`), `UGameEngine=0x10F8`, `UGameViewportClient=0x3B0`, `UUserWidget=0x2E0`, `UCommonUserWidget=0x308`, `UCommonActivatableWidget=0x430`.

### 5.3 Enhanced Input & CommonUI Struct Offsets
- **`UInputMappingContext`:** `+0x30 Mappings (TArray<FEnhancedActionKeyMapping>)`.
- **`FEnhancedActionKeyMapping` (`sizeof = 0x50`):** `+0x00 Triggers`, `+0x10 Modifiers`, `+0x20 Action`, `+0x28 Key (FKey, 0x18B: +0x00 FName KeyName, +0x08 TSharedPtr<FKeyDetails>)`, `+0x40 bShouldBeIgnored:1`, `+0x41 SettingBehavior`, `+0x48 PlayerMappableKeySettings`.
- **`UInputModifierNegate`:** `+0x28 bX`, `+0x29 bY`, `+0x2A bZ`.
- **`UInputModifierScalar`:** `+0x28 Scalar (FVector, 24B f64[3])`.
- **`UInputModifierDeadZone`:** `+0x28 LowerThreshold (f32)`, `+0x2C UpperThreshold (f32)`, `+0x30 Type (u8)`.
- **`UInputModifierSwizzleAxis`:** `+0x28 Order (u8)`.
- **`UCommonInputSubsystem`:** `+0x91 CurrentInputType (0=KBM, 1=Gamepad, 2=Touch)`, `+0x94 GamepadInputType (FName)`.
- **`UCommonInputPlatformSettings`:** `+0x40 DefaultInputType`, `+0x41..0x43 bSupports{KBM,Touch,Gamepad}`, `+0x44 DefaultGamepadName`, `+0x4C bCanChangeGamepadType`, `+0x50 ControllerData`, `+0x60 ControllerDataClasses`.
- **`UCommonInputBaseControllerData`:** `+0x28 InputType`, `+0x2C GamepadName`, `+0xC8 InputBrushDataMap (TArray<FCommonInputKeyBrushConfiguration>)`.
- **`FCommonInputKeyBrushConfiguration` (`sizeof = 0xF0`):** `+0x00 Key (FKey, 0x18B padded to 0x20)`, `+0x20 KeyBrush (FSlateBrush, 0xD0B; +0x18 ImageSize, +0x90 ResourceObject, +0x98 ResourceName)`.
- **`FCommonInputActionDataBase`:** `+0x30 KeyboardInputTypeInfo (0x100B)`, `+0x130 DefaultGamepadInputTypeInfo (0x100B)`, `+0x230 GamepadInputOverrides`. Inside `FCommonInputTypeInfo`: `+0x00 Key`, `+0x18 OverrideState`, `+0x19 bActionRequiresHold`, `+0x1C HoldTime`, `+0x30 OverrideBrush`.
- **`UCommonActionWidget`:** `+0x270 IconRimBrush (0xD0B)`, `+0x340 InputActions`, `+0x350 EnhancedInputAction`.

---

## 6. Verified UE 5.4.4 GVAS Binary Layout (`.sav` Files)

Verified byte-for-byte against `MasterSaveData.sav`, `user_0.sav`, and `Tutorial_Home_0.sav`:
1. **`FSaveGameHeader`:** `Magic="GVAS"`, `SaveGameFileVersion=3`, `PackageVersionUE4=522`, `PackageVersionUE5=1012`, `EngineVersion=(5,4,4,35576357,"++UE5+Release-5.4")`, `CustomVersionFormat=3`, `CustomVersionCount=80` (`80 * 20B`), `SaveGameClassName` (`FString`), **`+1B 0x00` unversioned/overridden prefix**.
2. **`FPropertyTag` (UE 5.4 CompleteTypeName):** `PropName (FString)` -> if `"None"` end -> `TypeNode { Name, InnerCount, Children[] }` -> `ValueSize (i32)` -> `Flags (u8)`:
   - `0x01`: `ArrayIndex (i32)`, `0x02`: `PropertyGuid (16B)`, `0x04`: `HasExtensions (u8)`, `0x08`: `HasBinaryOrNativeSerialize`, `0x10`: `BoolTrue`.
3. **`MapProperty` & `SetProperty`:** Begin with `i32 NumKeysToRemove` + `NumKeysToRemove` serialized keys **before** `i32 NumEntries` (observed live: `user_0.sav::LevelSaves` has `NumKeysToRemove = 2`).
4. **Native Struct Arrays (`ArrayProperty<StructProperty<Vector>>` with `flags & 0x08`):** `i32 Count` followed directly by packed native elements (e.g. `24B` per LWC `Vector`), with NO inner `FPropertyTag`.
5. **Enum `ByteProperty` in Maps (`ByteProperty<EnumName<...>>`):** Serialized as `FString` (`"Enum_UserAdjustmentType::NewEnumerator6"`), NOT a single byte!
6. **Trailer:** `4` zero bytes (`00 00 00 00`) immediately after the top-level `"None"` terminator.

---

## 7. Engine Quirks & Gotchas

1. **`PlayerMappableKeySettings` Collision:** 7 IAs share `"ToggleAimMode"`, 2 share `"Cut"`, 25 are `None`. Always mutate live `UInputMappingContext::Mappings` directly + `RequestRebuildControlMappings`.
2. **Controller Invert-Y Baseline Sign:** `IA_Cursor <- Gamepad_Right2D` ships with `UInputModifierNegate(bY=true)`. Apply `bY = !controller_invert_y`; Mouse `Mouse2D` uses `bY = mouse_invert_y`.
3. **MSVC `CCallbackBase` Reversed-`Run` Vtable:** Slot 0 = 3-arg `Run`, Slot 1 = 1-arg `Run`, Slot 2 = `GetCallbackSizeBytes`.
4. **Save Pollution Guard:** Suppress `GameInstance_LUTT_C::UpdateUserOptionWithNewValue` on all mod-owned `UI_Row_*` widgets.
5. **Asset Whitelists:** Include all 11 `CI_*` clothing items (36 total) and all 66 `DS_*` decoration styles (including `v1.2.1` `DS_Cable_TinselGold` and all 3 `/Game/Meshes/Decorations/ValentinesLunar/` items). Blacklist `^LS_Inactive`, `^CinemaLoop_`, `^Seq_Snoring`, and ambient `BPSequences` from cutscene sync/Vote-to-Skip.
