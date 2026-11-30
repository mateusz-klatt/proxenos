#!/usr/bin/env python3
"""Verify Windows PE icon-group and version resources against an .ico file.

Release verification tool invoked in isolation (`python3 -I`) by
`.github/workflows/release.yml` to check cross-built `proxenos.exe` binaries.

Stricter than the inline checks it replaced
------------------------------------------
Compared to the two inline Python blocks previously in `release.yml`, this
script deliberately rejects six additional malformed inputs:

1. Optional-header magic values other than PE32 (`0x010B`) or PE32+ (`0x020B`),
   such as `0x9999` (previously treated as PE32+).
2. A `.rsrc` data-directory entry located outside the declared optional header
   (`dd_off + 24 > opt_off + opt_size`).
3. A declared resource span extending past the end of the file even when all
   referenced bytes fit before EOF (`rptr + rel + length > len(data)`).
4. A reference `.ico` with a nonzero header reserved field (`idReserved != 0`).
5. A reference `.ico` with a non-icon header type (`idType != 1`).
6. A zero-frame `.ico` (`idCount == 0`) even when paired with a zero-count
   `GRPICONDIR`.

The verified input is always Proxenos's own Rust-built executable linking the
`.rsrc` object produced by `src/winres.rs` and `src/embed_icons.rs` from
`assets/proxenos.ico` (6 frames, `idReserved == 0`, `idType == 1`, valid
PE32/PE32+ headers, and bounded section spans), so these stricter checks
cannot reject a valid release.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import struct
import sys

RT_ICON = 3
RT_GROUP_ICON = 14
RT_VERSION = 16
LANG_EN_US = 0x0409
DIR_FLAG = 0x8000_0000
PE32_MAGIC = 0x010B
PE32_PLUS_MAGIC = 0x020B
VS_FFI_SIGNATURE = 0xFEEF_04BD


class IconVerificationError(AssertionError):
    """Raised when a PE binary fails icon-group or resource verification."""


def _unpack_from(
    fmt: str, buf: bytes, offset: int, path: Path | str, what: str
) -> tuple[int, ...]:
    size = struct.calcsize(fmt)
    if offset < 0 or offset + size > len(buf):
        raise IconVerificationError(f"{path}: truncated {what} at offset {offset:#x}")
    return struct.unpack_from(fmt, buf, offset)


def parse_pe_resources(
    data: bytes,
    path: Path | str = "<pe>",
    expected_machine: int | None = None,
) -> dict[tuple[int, int, int], bytes]:
    """Parse the 3-level PE `.rsrc` tree into `(type_id, item_id, lang_id) -> bytes`."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise IconVerificationError(f"{path}: missing MZ header")

    pe_offset = _unpack_from("<I", data, 0x3C, path, "DOS e_lfanew")[0]
    if pe_offset + 24 > len(data) or data[pe_offset : pe_offset + 4] != b"PE\x00\x00":
        raise IconVerificationError(f"{path}: missing PE signature")

    machine, num_sections = _unpack_from("<HH", data, pe_offset + 4, path, "COFF header")
    if expected_machine is not None and machine != expected_machine:
        raise IconVerificationError(
            f"{path}: wrong PE machine {machine:#x}, expected {expected_machine:#x}"
        )

    opt_size = _unpack_from("<H", data, pe_offset + 20, path, "COFF optional header size")[0]
    opt_off = pe_offset + 24
    if opt_off + opt_size > len(data):
        raise IconVerificationError(f"{path}: truncated PE optional header")

    magic = _unpack_from("<H", data, opt_off, path, "PE optional header magic")[0]
    if magic == PE32_MAGIC:
        dd_off = opt_off + 96
    elif magic == PE32_PLUS_MAGIC:
        dd_off = opt_off + 112
    else:
        raise IconVerificationError(f"{path}: unexpected PE optional header magic {magic:#x}")

    if dd_off + 24 > opt_off + opt_size:
        raise IconVerificationError(f"{path}: truncated PE data directory")
    rsrc_rva, rsrc_size = _unpack_from("<II", data, dd_off + 16, path, "PE .rsrc data directory")
    if not rsrc_rva or not rsrc_size:
        raise IconVerificationError(f"{path}: missing PE .rsrc directory")

    sec_off = opt_off + opt_size
    sections: list[tuple[int, int, int, int]] = []
    for idx in range(num_sections):
        s = sec_off + idx * 40
        _unpack_from("<8s", data, s, path, f"section header {idx}")
        vsize, va, rsize, rptr = _unpack_from("<IIII", data, s + 8, path, f"section header {idx}")
        sections.append((va, max(vsize, rsize), rptr, rsize))

    def rva_off(rva: int, length: int) -> int:
        for va, span, rptr, rsize in sections:
            if va <= rva < va + span:
                rel = rva - va
                if rel + length > rsize or rptr + rel + length > len(data):
                    raise IconVerificationError(f"{path}: RVA {rva:#x} out of raw section")
                return rptr + rel
        raise IconVerificationError(f"{path}: unmapped RVA {rva:#x}")

    rsrc_base = rva_off(rsrc_rva, rsrc_size)
    rsrc = data[rsrc_base : rsrc_base + rsrc_size]

    def dir_entries(dir_off: int) -> list[tuple[int, int]]:
        named, ids = _unpack_from("<HH", rsrc, dir_off + 12, path, "resource directory header")
        total = named + ids
        _unpack_from(f"<{total * 2}I", rsrc, dir_off + 16, path, "resource directory entries")
        return [
            struct.unpack_from("<II", rsrc, dir_off + 16 + j * 8)
            for j in range(total)
        ]

    resources: dict[tuple[int, int, int], bytes] = {}
    for tid, tnext in dir_entries(0):
        if (tid & DIR_FLAG) or not (tnext & DIR_FLAG):
            continue
        for iid, inext in dir_entries(tnext & 0x7FFF_FFFF):
            if (iid & DIR_FLAG) or not (inext & DIR_FLAG):
                continue
            for lid, doff in dir_entries(inext & 0x7FFF_FFFF):
                if doff & DIR_FLAG:
                    continue
                drva, dsize = _unpack_from("<II", rsrc, doff, path, "resource data entry")
                foff = rva_off(drva, dsize)
                resources[(tid, iid, lid)] = data[foff : foff + dsize]
    return resources


def verify_icon_group(
    path: Path | str,
    resources: dict[tuple[int, int, int], bytes],
    ico_bytes: bytes,
) -> None:
    """Verify `RT_GROUP_ICON` header, entry metadata, `nID -> RT_ICON`, and frame bytes."""
    if len(ico_bytes) < 6:
        raise IconVerificationError(f"{path}: ICO is truncated")
    ico_reserved, ico_type, ico_count = struct.unpack_from("<HHH", ico_bytes, 0)
    if ico_reserved != 0:
        raise IconVerificationError(f"{path}: ICO idReserved is {ico_reserved}, expected 0")
    if ico_type != 1:
        raise IconVerificationError(f"{path}: ICO idType is {ico_type}, expected 1 (icon)")
    if ico_count == 0:
        raise IconVerificationError(f"{path}: ICO idCount is 0, expected at least 1 frame")

    group = resources.get((RT_GROUP_ICON, 1, LANG_EN_US))
    if group is None:
        raise IconVerificationError(f"{path}: missing RT_GROUP_ICON")
    if len(group) < 6:
        raise IconVerificationError(
            f"{path}: RT_GROUP_ICON payload is shorter than a GRPICONDIR header"
        )

    reserved, icon_type, count = struct.unpack_from("<HHH", group, 0)
    if reserved != 0:
        raise IconVerificationError(
            f"{path}: GRPICONDIR.idReserved is {reserved}, expected 0"
        )
    if icon_type != 1:
        raise IconVerificationError(
            f"{path}: GRPICONDIR.idType is {icon_type}, expected 1 (icon)"
        )
    if count != ico_count:
        raise IconVerificationError(
            f"{path}: GRPICONDIR.idCount is {count}, expected {ico_count} ICO frames"
        )
    expected_len = 6 + count * 14
    if len(group) != expected_len:
        raise IconVerificationError(
            f"{path}: RT_GROUP_ICON is {len(group)} bytes, expected {expected_len}"
        )

    # Windows selects a frame from this metadata, so equal image bytes are not enough.
    for idx in range(count):
        base = 6 + idx * 14
        width, height, color_count, entry_reserved, planes, bit_count = struct.unpack_from(
            "<BBBBHH", group, base
        )
        dw_bytes, nid = struct.unpack_from("<IH", group, base + 8)
        ico_entry = 6 + idx * 16
        if ico_entry + 16 > len(ico_bytes):
            raise IconVerificationError(f"{path}: ICO directory truncated")
        ico_width, ico_height, ico_color, _ico_reserved, ico_planes, ico_bit = struct.unpack_from(
            "<BBBBHH", ico_bytes, ico_entry
        )

        for field, actual, expected in (
            ("bWidth", width, ico_width),
            ("bHeight", height, ico_height),
            ("bColorCount", color_count, ico_color),
            ("bReserved", entry_reserved, 0),
            ("wPlanes", planes, ico_planes),
            ("wBitCount", bit_count, ico_bit),
        ):
            if actual != expected:
                if field == "bReserved":
                    raise IconVerificationError(
                        f"{path}: GRPICONDIR entry {idx} bReserved is {actual}, expected 0"
                    )
                raise IconVerificationError(
                    f"{path}: GRPICONDIR entry {idx} {field} {actual} != ICO {field} {expected}"
                )

        ico_size, ico_off = struct.unpack_from("<II", ico_bytes, ico_entry + 8)
        if dw_bytes != ico_size:
            raise IconVerificationError(
                f"{path}: GRPICONDIR entry {idx} dwBytesInRes {dw_bytes} != ICO frame {ico_size}"
            )
        icon = resources.get((RT_ICON, int(nid), LANG_EN_US))
        if icon is None:
            raise IconVerificationError(
                f"{path}: GRPICONDIR entry {idx} nID {nid} does not refer to an RT_ICON"
            )
        if ico_off + ico_size > len(ico_bytes):
            raise IconVerificationError(f"{path}: ICO frame {idx} is out of range")
        frame = ico_bytes[ico_off : ico_off + ico_size]
        if len(icon) != ico_size:
            raise IconVerificationError(
                f"{path}: RT_ICON {nid} length {len(icon)} != ICO frame {ico_size}"
            )
        if icon != frame:
            raise IconVerificationError(
                f"{path}: RT_ICON {nid} bytes do not equal ICO frame {idx}"
            )


def verify_version_resource(path: Path | str, resources: dict[tuple[int, int, int], bytes]) -> None:
    """Verify `RT_VERSION` presence, `VS_FIXEDFILEINFO` signature, and `OriginalFilename`."""
    ver = resources.get((RT_VERSION, 1, LANG_EN_US))
    if ver is None:
        raise IconVerificationError(f"{path}: missing RT_VERSION")
    if struct.pack("<I", VS_FFI_SIGNATURE) not in ver:
        raise IconVerificationError(f"{path}: missing VS_FIXEDFILEINFO")
    if "proxenos.exe\0".encode("utf-16le") not in ver:
        raise IconVerificationError(f"{path}: missing OriginalFilename")


def verify_pe(
    path: Path,
    ico_bytes: bytes,
    *,
    expected_machine: int | None = None,
    check_version: bool = False,
) -> None:
    """Verify a PE executable's icon group (and optionally machine type and `RT_VERSION`)."""
    data = path.read_bytes()
    resources = parse_pe_resources(data, path=path, expected_machine=expected_machine)
    verify_icon_group(path, resources, ico_bytes)
    if check_version:
        verify_version_resource(path, resources)
        ico_count = struct.unpack_from("<H", ico_bytes, 4)[0]
        for idx in range(ico_count):
            size, off = struct.unpack_from("<II", ico_bytes, 6 + idx * 16 + 8)
            if resources.get((RT_ICON, idx + 1, LANG_EN_US)) != ico_bytes[off : off + size]:
                raise IconVerificationError(f"{path}: RT_ICON {idx + 1} mismatch")


def _parse_int(value: str) -> int:
    return int(value, 0)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify Windows PE RT_GROUP_ICON / RT_ICON resources against an .ico file."
    )
    parser.add_argument(
        "pe_paths",
        nargs="+",
        type=Path,
        help="Path(s) to Windows PE executable(s) to verify.",
    )
    parser.add_argument(
        "--ico",
        type=Path,
        default=Path("assets/proxenos.ico"),
        help="Reference .ico file (default: assets/proxenos.ico).",
    )
    parser.add_argument(
        "--machine",
        type=_parse_int,
        default=None,
        help="Expected COFF machine type (e.g. 0x8664 or 0xAA64).",
    )
    parser.add_argument(
        "--check-version",
        action="store_true",
        help="Also verify RT_VERSION and sequential RT_ICON IDs 1..N.",
    )
    args = parser.parse_args(argv)

    try:
        ico_bytes = args.ico.read_bytes()
        for pe_path in args.pe_paths:
            verify_pe(
                pe_path,
                ico_bytes,
                expected_machine=args.machine,
                check_version=args.check_version,
            )
    except (IconVerificationError, OSError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
