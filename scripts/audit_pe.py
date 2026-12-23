#!/usr/bin/env python3
"""Standalone pure-Python Win64 PE export & import validator for `winhttp.dll`.

Verifies that a built `winhttp.dll` proxy matches the 70 named exports and ordinals
in `crates/lutt-coop-dll/winhttp.def`, confirms every exported name exists in
System32 `winhttp.dll`, checks exact ordinals when System32 also has 70 exports,
and verifies zero forbidden DLLs or focus-stealing Win32 imports.
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import struct
import sys
from typing import Any

SYSTEM32_WINHTTP = pathlib.Path(
    os.environ.get("SystemRoot", r"C:\Windows")
) / "System32" / "winhttp.dll"

DEFAULT_WINHTTP_DEF = (
    pathlib.Path(__file__).resolve().parent.parent
    / "crates"
    / "lutt-coop-dll"
    / "winhttp.def"
)

FORBIDDEN_IMPORT_DLLS = {
    "steam_api64.dll",
    "gameoverlayrenderer64.dll",
}

FORBIDDEN_FOCUS_IMPORTS = {
    "SetForegroundWindow",
    "AllowSetForegroundWindow",
    "BringWindowToTop",
}


class PeImage:
    def __init__(self, path: pathlib.Path) -> None:
        self.path = pathlib.Path(path)
        self.data = self.path.read_bytes()
        if len(self.data) < 0x100 or self.data[:2] != b"MZ":
            raise ValueError(f"Not a valid PE file: {self.path}")
        pe_off = struct.unpack_from("<I", self.data, 0x3C)[0]
        if self.data[pe_off : pe_off + 4] != b"PE\x00\x00":
            raise ValueError(f"Missing PE signature: {self.path}")
        self.num_sections = struct.unpack_from("<H", self.data, pe_off + 6)[0]
        opt_size = struct.unpack_from("<H", self.data, pe_off + 20)[0]
        opt_off = pe_off + 24
        magic = struct.unpack_from("<H", self.data, opt_off)[0]
        if magic != 0x20B:
            raise ValueError(f"Expected PE32+ (Win64), got magic {magic:#x}")
        self.dd_off = opt_off + 112
        sec_off = opt_off + opt_size
        self.sections: list[tuple[int, int, int]] = []
        for i in range(self.num_sections):
            s = sec_off + i * 40
            vsize, va, rsize, roff = struct.unpack_from("<IIII", self.data, s + 8)
            self.sections.append((va, max(vsize, rsize), roff))

    def data_dir(self, index: int) -> tuple[int, int]:
        return struct.unpack_from("<II", self.data, self.dd_off + index * 8)

    def rva_to_off(self, rva: int) -> int:
        for va, sz, roff in self.sections:
            if va <= rva < va + sz:
                return roff + (rva - va)
        raise ValueError(f"RVA {rva:#x} outside sections in {self.path}")

    def read_cstr(self, rva: int) -> str:
        off = self.rva_to_off(rva)
        end = self.data.index(b"\x00", off)
        return self.data[off:end].decode("ascii", errors="replace")

    def exports(self) -> dict[str, Any]:
        exp_rva, _exp_size = self.data_dir(0)
        if exp_rva == 0:
            return {"count": 0, "named": 0, "unnamed": 0, "entries": []}
        eoff = self.rva_to_off(exp_rva)
        (
            _chars,
            _ts,
            _maj,
            _min,
            _name_rva,
            base,
            num_funcs,
            num_names,
            funcs_rva,
            names_rva,
            ords_rva,
        ) = struct.unpack_from("<IIHHIIIIIII", self.data, eoff)
        idx_to_name: dict[int, str] = {}
        for i in range(num_names):
            nrva = struct.unpack_from("<I", self.data, self.rva_to_off(names_rva + i * 4))[0]
            ord_idx = struct.unpack_from("<H", self.data, self.rva_to_off(ords_rva + i * 2))[0]
            idx_to_name[ord_idx] = self.read_cstr(nrva)
        entries = []
        unnamed = 0
        for i in range(num_funcs):
            frva = struct.unpack_from("<I", self.data, self.rva_to_off(funcs_rva + i * 4))[0]
            if frva == 0:
                continue
            name = idx_to_name.get(i)
            if name is None:
                unnamed += 1
            entries.append({"ordinal": base + i, "name": name, "rva": frva})
        return {
            "count": len(entries),
            "named": len(entries) - unnamed,
            "unnamed": unnamed,
            "entries": entries,
        }

    def imports(self) -> dict[str, list[str]]:
        result: dict[str, list[str]] = {}
        imp_rva, _ = self.data_dir(1)
        if imp_rva != 0:
            off = self.rva_to_off(imp_rva)
            while True:
                orig_first, _ts, _fwd, name_rva, first_thunk = struct.unpack_from(
                    "<IIIII", self.data, off
                )
                if orig_first == 0 and name_rva == 0 and first_thunk == 0:
                    break
                dll = self.read_cstr(name_rva).lower()
                thunk_rva = orig_first or first_thunk
                funcs: list[str] = []
                if thunk_rva:
                    toff = self.rva_to_off(thunk_rva)
                    while True:
                        val = struct.unpack_from("<Q", self.data, toff)[0]
                        if val == 0:
                            break
                        if val & (1 << 63):
                            funcs.append(f"#{val & 0xFFFF}")
                        else:
                            funcs.append(self.read_cstr(int(val & 0x7FFFFFFF) + 2))
                        toff += 8
                result.setdefault(dll, []).extend(funcs)
                off += 20

        delay_rva, _ = self.data_dir(13)
        if delay_rva != 0:
            off = self.rva_to_off(delay_rva)
            while True:
                _attrs, name_rva = struct.unpack_from("<II", self.data, off)
                if name_rva == 0:
                    break
                dll = self.read_cstr(name_rva).lower()
                result.setdefault(f"delay:{dll}", [])
                off += 32
        return result


def parse_def_exports(def_path: pathlib.Path) -> list[tuple[int, str]]:
    """Parse `(ordinal, export_name)` pairs from a MSVC `.def` file sorted by ordinal."""
    in_exports = False
    pairs: list[tuple[int, str]] = []
    line_re = re.compile(r"^(\S+)\s*=\s*\S+\s+@(\d+)(?:\s+PRIVATE)?$")
    for raw in def_path.read_text(encoding="utf-8").splitlines():
        line = raw.split(";", 1)[0].strip()
        if not line or line.upper().startswith("LIBRARY"):
            continue
        if line.upper() == "EXPORTS":
            in_exports = True
            continue
        if not in_exports:
            continue
        match = line_re.match(line)
        if not match:
            raise ValueError(f"Unexpected .def export line in {def_path}: {raw!r}")
        name, ordinal = match.group(1), int(match.group(2))
        pairs.append((ordinal, name))
    pairs.sort(key=lambda item: item[0])
    return pairs


def audit_winhttp_dll(
    dll_path: pathlib.Path,
    sys32_path: pathlib.Path = SYSTEM32_WINHTTP,
    def_path: pathlib.Path = DEFAULT_WINHTTP_DEF,
) -> dict[str, Any]:
    target = PeImage(dll_path)
    ref = PeImage(sys32_path)
    t_exp = target.exports()
    r_exp = ref.exports()
    imps = target.imports()

    def_pairs = parse_def_exports(def_path)
    ref_pairs = [(e["ordinal"], e["name"]) for e in r_exp["entries"]]
    tgt_pairs = [(e["ordinal"], e["name"]) for e in t_exp["entries"]]

    def_names = {name for _, name in def_pairs}
    ref_names = {e["name"] for e in r_exp["entries"] if e["name"]}
    tgt_names = {e["name"] for e in t_exp["entries"] if e["name"]}
    missing = sorted(def_names - tgt_names)
    extra = sorted(tgt_names - def_names)
    missing_in_sys32 = sorted(tgt_names - ref_names)
    ordinal_exact = tgt_pairs == def_pairs
    if len(ref_pairs) == len(def_pairs):
        ordinal_exact = ordinal_exact and (ref_pairs == tgt_pairs)

    imported_dlls = {k.removeprefix("delay:") for k in imps}
    bad_dlls = sorted(imported_dlls & FORBIDDEN_IMPORT_DLLS)
    all_funcs = {fn for fns in imps.values() for fn in fns}
    bad_funcs = sorted(all_funcs & FORBIDDEN_FOCUS_IMPORTS)

    ok = (
        t_exp["count"] == 70
        and t_exp["named"] == 70
        and t_exp["unnamed"] == 0
        and not missing
        and not extra
        and not missing_in_sys32
        and ordinal_exact
        and not bad_dlls
        and not bad_funcs
    )
    return {
        "ok": ok,
        "dll_path": str(dll_path),
        "export_count": t_exp["count"],
        "named_exports": t_exp["named"],
        "unnamed_exports": t_exp["unnamed"],
        "ordinal_exact_match": ordinal_exact,
        "missing_exports": missing,
        "extra_exports": extra,
        "missing_in_sys32": missing_in_sys32,
        "imported_dlls": sorted(imps.keys()),
        "forbidden_dlls": bad_dlls,
        "forbidden_focus_imports": bad_funcs,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify Win64 PE export table & import safety of winhttp.dll."
    )
    parser.add_argument("--dll", required=True, type=pathlib.Path, help="Path to built winhttp.dll")
    parser.add_argument(
        "--ref",
        type=pathlib.Path,
        default=SYSTEM32_WINHTTP,
        help="Path to reference System32 winhttp.dll",
    )
    parser.add_argument(
        "--def",
        dest="def_path",
        type=pathlib.Path,
        default=DEFAULT_WINHTTP_DEF,
        help="Path to reference winhttp.def file",
    )
    args = parser.parse_args(argv)
    report = audit_winhttp_dll(args.dll, args.ref, args.def_path)
    print(json.dumps(report, indent=2))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
