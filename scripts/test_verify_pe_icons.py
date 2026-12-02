#!/usr/bin/env python3
"""Mutation tests and shared fixture generator for the PE icon-group verifiers.

Exercises `scripts/verify_pe_icons.py` directly under `python3 -I -m unittest`
and optionally writes the exact same PE fixtures plus the extracted PowerShell
`Assert-ProxenosIconGroup` function for the Windows CI job (`--write-fixtures`).
"""

from __future__ import annotations

from contextlib import redirect_stderr
from dataclasses import dataclass
import importlib.util
import io
import json
from pathlib import Path
import re
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
ICO_PATH = REPO_ROOT / "assets" / "proxenos.ico"
RELEASE_YML_PATH = REPO_ROOT / ".github" / "workflows" / "release.yml"
VERIFIER_PATH = Path(__file__).resolve().with_name("verify_pe_icons.py")


def _load_verifier():
    spec = importlib.util.spec_from_file_location("verify_pe_icons", VERIFIER_PATH)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {VERIFIER_PATH}")
    module = importlib.util.module_from_spec(spec)
    sys.modules["verify_pe_icons"] = module
    spec.loader.exec_module(module)
    return module


verify_pe_icons = _load_verifier()
IconVerificationError = verify_pe_icons.IconVerificationError

# Independent PE/COFF and Windows resource constants from the spec and matching
# `src/winres.rs`. Never imported from `verify_pe_icons` so wrong constants in
# the checker fail these tests.
RT_ICON = 3
RT_GROUP_ICON = 14
RT_VERSION = 16
LANG_EN_US = 0x0409
DIR_FLAG = 0x8000_0000
PE32_MAGIC = 0x010B
PE32_PLUS_MAGIC = 0x020B
VS_FFI_SIGNATURE = 0xFEEF_04BD


@dataclass(frozen=True)
class FixtureCase:
    name: str
    pe_bytes: bytes
    expect_ok: bool
    expected_error: str | None = None


def parse_ico_frames(ico_bytes: bytes) -> list[tuple[int, int, int, int, int, bytes]]:
    reserved, ico_type, count = struct.unpack_from("<HHH", ico_bytes, 0)
    if reserved != 0 or ico_type != 1 or count == 0:
        raise ValueError("invalid ICO header")
    frames = []
    for idx in range(count):
        base = 6 + idx * 16
        width, height, color_count, _res, planes, bit_count, size, offset = struct.unpack_from(
            "<BBBBHHII", ico_bytes, base
        )
        frames.append(
            (width, height, color_count, planes, bit_count, ico_bytes[offset : offset + size])
        )
    return frames


def build_group_icon(frames: list[tuple[int, int, int, int, int, bytes]]) -> bytearray:
    out = bytearray(struct.pack("<HHH", 0, 1, len(frames)))
    for idx, (width, height, color_count, planes, bit_count, data) in enumerate(frames):
        out.extend(
            struct.pack(
                "<BBBBHHIH",
                width,
                height,
                color_count,
                0,
                planes,
                bit_count,
                len(data),
                idx + 1,
            )
        )
    return out


def minimal_version_resource() -> bytes:
    return struct.pack("<I", VS_FFI_SIGNATURE) + "proxenos.exe\0".encode("utf-16le")


def build_rsrc_section(
    groups: list[tuple[int, list[tuple[int, int, bytes]]]],
    section_va: int,
) -> bytes:
    """Build a 3-level Windows PE `.rsrc` section matching `src/winres.rs`."""
    groups = sorted(groups, key=lambda g: g[0])
    total_items = sum(len(items) for _, items in groups)

    root_len = 16 + len(groups) * 8
    type_dir_offsets: list[int] = []
    cursor = root_len
    for _, items in groups:
        type_dir_offsets.append(cursor)
        cursor += 16 + len(items) * 8

    lang_dirs_start = cursor
    lang_dir_len = 16 + 8
    data_entries_start = lang_dirs_start + total_items * lang_dir_len
    payloads_start = data_entries_start + total_items * 16

    payload_offsets: list[int] = []
    data_cursor = payloads_start
    for _, items in groups:
        for _, _, payload in items:
            payload_offsets.append(data_cursor)
            data_cursor = (data_cursor + len(payload) + 3) & ~3

    # Ensure at least one byte after a zero-length final payload so RVA < span.
    if total_items > 0 and data_cursor == payload_offsets[-1]:
        data_cursor += 4

    rsrc = bytearray()

    def push_dir_header(id_count: int) -> None:
        rsrc.extend(struct.pack("<IIHHHH", 0, 0, 0, 0, 0, id_count))

    # Level 1: Type directory
    push_dir_header(len(groups))
    for (type_id, _), dir_off in zip(groups, type_dir_offsets):
        rsrc.extend(struct.pack("<II", type_id, DIR_FLAG | dir_off))

    # Level 2: ID directories
    item_index = 0
    for _, items in groups:
        push_dir_header(len(items))
        for item_id, _, _ in items:
            lang_off = lang_dirs_start + item_index * lang_dir_len
            rsrc.extend(struct.pack("<II", item_id, DIR_FLAG | lang_off))
            item_index += 1

    # Level 3: Language directories
    flat_items = [
        (item_id, lang_id, payload) for _, items in groups for item_id, lang_id, payload in items
    ]
    for idx, (_, lang_id, _) in enumerate(flat_items):
        push_dir_header(1)
        data_entry_off = data_entries_start + idx * 16
        rsrc.extend(struct.pack("<II", lang_id, data_entry_off))

    # IMAGE_RESOURCE_DATA_ENTRY records (RVAs relative to image base).
    for idx, (_, _, payload) in enumerate(flat_items):
        rva = section_va + payload_offsets[idx]
        rsrc.extend(struct.pack("<IIII", rva, len(payload), 0, 0))

    # 4-byte aligned raw payloads.
    for _, _, payload in flat_items:
        rsrc.extend(payload)
        while len(rsrc) % 4 != 0:
            rsrc.append(0)

    while len(rsrc) < data_cursor:
        rsrc.append(0)

    return bytes(rsrc)


def build_synthetic_pe(
    groups: list[tuple[int, list[tuple[int, int, bytes]]]],
    *,
    machine: int = 0x8664,
    pe32: bool = False,
    include_rsrc: bool = True,
) -> bytes:
    """Build a minimal valid PE32 or PE32+ image containing `.rsrc`."""
    section_va = 0x1000
    rsrc = build_rsrc_section(groups, section_va) if include_rsrc else b""

    pe_offset = 0x40
    dos = bytearray(pe_offset)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, pe_offset)

    opt_size = 224 if pe32 else 240
    magic = PE32_MAGIC if pe32 else PE32_PLUS_MAGIC
    num_sections = 1 if include_rsrc else 0

    coff = struct.pack(
        "<4sHHIIIHH",
        b"PE\x00\x00",
        machine,
        num_sections,
        0,
        0,
        0,
        opt_size,
        0x0022,
    )

    opt = bytearray(opt_size)
    struct.pack_into("<H", opt, 0, magic)
    num_rva_off = 92 if pe32 else 108
    dd_off = 96 if pe32 else 112
    struct.pack_into("<I", opt, num_rva_off, 16)
    if include_rsrc:
        struct.pack_into("<II", opt, dd_off + 16, section_va, len(rsrc))

    sec_table = bytearray()
    if include_rsrc:
        rsrc_ptr = pe_offset + len(coff) + len(opt) + 40
        sec_table.extend(
            struct.pack(
                "<8sIIIIIIHHI",
                b".rsrc\0\0\0",
                len(rsrc),
                section_va,
                len(rsrc),
                rsrc_ptr,
                0,
                0,
                0,
                0,
                0x4000_0040,
            )
        )

    return bytes(dos) + coff + bytes(opt) + bytes(sec_table) + rsrc


def _make_pe_from_parts(
    icon_items: list[tuple[int, int, bytes]],
    group_payload: bytes | None,
    *,
    include_version: bool = True,
    machine: int = 0x8664,
    pe32: bool = False,
) -> bytes:
    groups: list[tuple[int, list[tuple[int, int, bytes]]]] = [
        (RT_ICON, sorted(icon_items, key=lambda item: item[0])),
    ]
    if group_payload is not None:
        groups.append((RT_GROUP_ICON, [(1, LANG_EN_US, group_payload)]))
    if include_version:
        groups.append((RT_VERSION, [(1, LANG_EN_US, minimal_version_resource())]))
    return build_synthetic_pe(groups, machine=machine, pe32=pe32)


def build_shared_fixtures(ico_bytes: bytes) -> list[FixtureCase]:
    """Build valid and single-field mutated PE fixtures from `assets/proxenos.ico`."""
    frames = parse_ico_frames(ico_bytes)
    base_icons = [(idx + 1, LANG_EN_US, frame[5]) for idx, frame in enumerate(frames)]
    base_group = build_group_icon(frames)
    last_idx = len(frames) - 1

    def mutated_group(mutate_fn) -> bytes:
        buf = bytearray(base_group)
        mutate_fn(buf)
        return bytes(buf)

    cases: list[FixtureCase] = [
        FixtureCase(
            name="valid",
            pe_bytes=_make_pe_from_parts(base_icons, bytes(base_group)),
            expect_ok=True,
        ),
        FixtureCase(
            name="valid_pe32",
            pe_bytes=_make_pe_from_parts(base_icons, bytes(base_group), machine=0x014C, pe32=True),
            expect_ok=True,
        ),
        FixtureCase(
            name="bad_bWidth",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: b.__setitem__(6, 99))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 bWidth 99 != ICO bWidth 16",
        ),
        FixtureCase(
            name="bad_bHeight",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: b.__setitem__(7, 99))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 bHeight 99 != ICO bHeight 16",
        ),
        FixtureCase(
            name="bad_bColorCount",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: b.__setitem__(8, 16))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 bColorCount 16 != ICO bColorCount 0",
        ),
        FixtureCase(
            name="bad_bReserved",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: b.__setitem__(9, 1))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 bReserved is 1, expected 0",
        ),
        FixtureCase(
            name="bad_wPlanes",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<H", b, 10, 2))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 wPlanes 2 != ICO wPlanes 1",
        ),
        FixtureCase(
            name="bad_wBitCount",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<H", b, 12, 24))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 wBitCount 24 != ICO wBitCount 32",
        ),
        FixtureCase(
            name="bad_dwBytesInRes",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<I", b, 14, 999))
            ),
            expect_ok=False,
            expected_error=f"GRPICONDIR entry 0 dwBytesInRes 999 != ICO frame {len(frames[0][5])}",
        ),
        FixtureCase(
            name="missing_nid_rt_icon",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<H", b, 18, 99))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR entry 0 nID 99 does not refer to an RT_ICON",
        ),
        FixtureCase(
            name="bad_rt_icon_bytes",
            pe_bytes=_make_pe_from_parts(
                [(1, LANG_EN_US, bytes([base_icons[0][2][0] ^ 0xFF]) + base_icons[0][2][1:])]
                + base_icons[1:],
                bytes(base_group),
            ),
            expect_ok=False,
            expected_error="RT_ICON 1 bytes do not equal ICO frame 0",
        ),
        FixtureCase(
            name="bad_rt_icon_length",
            pe_bytes=_make_pe_from_parts(
                [(1, LANG_EN_US, base_icons[0][2][:-1])] + base_icons[1:],
                bytes(base_group),
            ),
            expect_ok=False,
            expected_error=f"RT_ICON 1 length {len(frames[0][5]) - 1} != ICO frame {len(frames[0][5])}",
        ),
        FixtureCase(
            name="missing_group",
            pe_bytes=_make_pe_from_parts(base_icons, None),
            expect_ok=False,
            expected_error="missing RT_GROUP_ICON",
        ),
        FixtureCase(
            name="empty_group_zero_count",
            pe_bytes=_make_pe_from_parts(base_icons, struct.pack("<HHH", 0, 1, 0)),
            expect_ok=False,
            expected_error=f"GRPICONDIR.idCount is 0, expected {len(frames)} ICO frames",
        ),
        FixtureCase(
            name="empty_group_zero_bytes",
            pe_bytes=_make_pe_from_parts(base_icons, b""),
            expect_ok=False,
            expected_error="RT_GROUP_ICON payload is shorter than a GRPICONDIR header",
        ),
        FixtureCase(
            name="bad_group_id_reserved",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<H", b, 0, 1))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR.idReserved is 1, expected 0",
        ),
        FixtureCase(
            name="bad_group_id_type",
            pe_bytes=_make_pe_from_parts(
                base_icons, mutated_group(lambda b: struct.pack_into("<H", b, 2, 2))
            ),
            expect_ok=False,
            expected_error="GRPICONDIR.idType is 2, expected 1",
        ),
        FixtureCase(
            name="bad_group_length",
            pe_bytes=_make_pe_from_parts(base_icons, bytes(base_group) + b"\x00"),
            expect_ok=False,
            expected_error=f"RT_GROUP_ICON is {len(base_group) + 1} bytes, expected {len(base_group)}",
        ),
        FixtureCase(
            name="bad_last_bWidth",
            pe_bytes=_make_pe_from_parts(
                base_icons,
                mutated_group(lambda b: b.__setitem__(6 + last_idx * 14, 255)),
            ),
            expect_ok=False,
            expected_error=f"GRPICONDIR entry {last_idx} bWidth 255 != ICO bWidth {frames[last_idx][0]}",
        ),
    ]
    return cases


def extract_powershell_verifier(release_yml_path: Path) -> str:
    """Extract `$dirFlag` and `function Assert-ProxenosIconGroup` from `release.yml`."""
    lines = release_yml_path.read_text(encoding="utf-8").splitlines()
    fn_pattern = re.compile(r"^(\s*)function Assert-ProxenosIconGroup\(")
    matches = [(idx, m.group(1)) for idx, line in enumerate(lines) if (m := fn_pattern.match(line))]
    if len(matches) != 1:
        raise RuntimeError(
            f"expected 1 Assert-ProxenosIconGroup definition in {release_yml_path}, found {len(matches)}"
        )
    start_idx, indent = matches[0]
    block_start = start_idx
    if start_idx > 0 and lines[start_idx - 1].startswith(f"{indent}$dirFlag = "):
        block_start = start_idx - 1

    end_idx = None
    for idx in range(start_idx + 1, len(lines)):
        if lines[idx] == f"{indent}}}":
            end_idx = idx
            break
    if end_idx is None:
        raise RuntimeError(f"unterminated Assert-ProxenosIconGroup in {release_yml_path}")

    dedented: list[str] = []
    for line in lines[block_start : end_idx + 1]:
        if line == "":
            dedented.append("")
        elif line.startswith(indent):
            dedented.append(line[len(indent) :])
        else:
            raise RuntimeError(f"unexpected indentation inside Assert-ProxenosIconGroup: {line!r}")

    text = "\n".join(dedented) + "\n"
    if "$dirFlag = [uint32]2147483648" not in text:
        raise RuntimeError("extracted PowerShell verifier is missing $dirFlag definition")
    return text


def write_shared_fixtures(out_dir: Path) -> Path:
    """Write PE fixtures, `manifest.json`, and `Assert-ProxenosIconGroup.ps1` to `out_dir`."""
    out_dir.mkdir(parents=True, exist_ok=True)
    ico_bytes = ICO_PATH.read_bytes()
    cases = build_shared_fixtures(ico_bytes)
    manifest = []
    for case in cases:
        filename = f"{case.name}.exe"
        (out_dir / filename).write_bytes(case.pe_bytes)
        manifest.append(
            {
                "name": case.name,
                "file": filename,
                "expect_ok": case.expect_ok,
                "expected_error": case.expected_error,
            }
        )
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    (out_dir / "Assert-ProxenosIconGroup.ps1").write_text(
        extract_powershell_verifier(RELEASE_YML_PATH),
        encoding="utf-8",
    )
    return manifest_path


class VerifyPeIconsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.ico_bytes = ICO_PATH.read_bytes()
        cls.frames = parse_ico_frames(cls.ico_bytes)
        cls.base_icons = [(idx + 1, LANG_EN_US, frame[5]) for idx, frame in enumerate(cls.frames)]
        cls.base_group = build_group_icon(cls.frames)

    def test_accepts_valid_pe_and_shared_fixtures_reject_each_mutation(self) -> None:
        self.assertEqual(self.frames[-1][:2], (0, 0))
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            manifest_path = write_shared_fixtures(tmp_dir)
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertGreaterEqual(len(manifest), 14)
            self.assertIn("bad_last_bWidth", {entry["name"] for entry in manifest})

            for entry in manifest:
                pe_path = tmp_dir / entry["file"]
                with self.subTest(case=entry["name"]):
                    if entry["expect_ok"]:
                        verify_pe_icons.verify_pe(pe_path.read_bytes(), self.ico_bytes, check_version=True)
                    else:
                        with self.assertRaises(IconVerificationError) as ctx:
                            verify_pe_icons.verify_pe(pe_path.read_bytes(), self.ico_bytes, check_version=True)
                        self.assertIn(entry["expected_error"], str(ctx.exception))

    def test_rejects_unexpected_optional_header_magic(self) -> None:
        pe = bytearray(_make_pe_from_parts(self.base_icons, bytes(self.base_group)))
        struct.pack_into("<H", pe, 0x40 + 24, 0x9999)
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "bad_magic.exe"
            pe_path.write_bytes(bytes(pe))
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), self.ico_bytes)
            self.assertIn("unexpected PE optional header magic 0x9999", str(ctx.exception))

    def test_reports_which_pe_header_is_missing_or_incomplete(self) -> None:
        pe = _make_pe_from_parts(self.base_icons, bytes(self.base_group))
        optional_header = 0x40 + 24
        section_table = optional_header + 240
        for size, diagnostic in (
            (0x40, "missing PE signature"),
            (optional_header + 2, "truncated PE optional header"),
            (section_table + 8, "truncated section header 0"),
        ):
            with self.subTest(diagnostic=diagnostic):
                with self.assertRaisesRegex(IconVerificationError, diagnostic):
                    verify_pe_icons.verify_pe(pe[:size], self.ico_bytes)

    def test_rejects_a_resource_directory_with_no_section_mapping(self) -> None:
        pe = bytearray(_make_pe_from_parts(self.base_icons, bytes(self.base_group)))
        struct.pack_into("<H", pe, 0x40 + 6, 0)  # COFF NumberOfSections.
        with self.assertRaisesRegex(IconVerificationError, "unmapped RVA 0x1000"):
            verify_pe_icons.verify_pe(bytes(pe), self.ico_bytes)

    def test_loads_numeric_resource_leaves_and_skips_entries_at_the_wrong_depth(self) -> None:
        pe = bytearray(
            build_synthetic_pe(
                [
                    (
                        RT_ICON,
                        [
                            (1, LANG_EN_US, b"icon"),
                            (2, LANG_EN_US, b"extra"),
                            (3, LANG_EN_US, b"extra"),
                        ],
                    ),
                    (10, [(1, LANG_EN_US, b"extra")]),  # RT_RCDATA.
                ]
            )
        )
        resource_start = 0x40 + 24 + 240 + 40

        def target_field(directory: int, index: int) -> int:
            return resource_start + directory + 16 + index * 8 + 4

        def directory_offset(field: int) -> int:
            return struct.unpack_from("<I", pe, field)[0] & ~DIR_FLAG

        root_extra = target_field(0, 1)
        icon_type = directory_offset(target_field(0, 0))
        extra_item = target_field(icon_type, 1)
        extra_language = target_field(directory_offset(target_field(icon_type, 2)), 0)
        # Put leaves at the type and item levels and a subdirectory at the language level.
        struct.pack_into("<I", pe, root_extra, directory_offset(root_extra))
        struct.pack_into("<I", pe, extra_item, directory_offset(extra_item))
        struct.pack_into("<I", pe, extra_language, DIR_FLAG | directory_offset(extra_language))

        self.assertEqual(
            verify_pe_icons.parse_pe_resources(bytes(pe)), {(RT_ICON, 1, LANG_EN_US): b"icon"}
        )

    def test_rejects_resource_directory_outside_optional_header(self) -> None:
        section_va = 0x1000
        rsrc = build_rsrc_section(
            [
                (RT_ICON, sorted(self.base_icons, key=lambda item: item[0])),
                (RT_GROUP_ICON, [(1, LANG_EN_US, bytes(self.base_group))]),
                (RT_VERSION, [(1, LANG_EN_US, minimal_version_resource())]),
            ],
            section_va,
        )
        pe_offset = 0x40
        opt_size = 16
        opt_off = pe_offset + 24
        dd_off = opt_off + 112
        rsrc_ptr = dd_off + 24  # Place .rsrc after the out-of-bounds data directory entry.
        image = bytearray(rsrc_ptr)
        image[0:2] = b"MZ"
        struct.pack_into("<I", image, 0x3C, pe_offset)
        struct.pack_into(
            "<4sHHIIIHH",
            image,
            pe_offset,
            b"PE\x00\x00",
            0x8664,
            1,
            0,
            0,
            0,
            opt_size,
            0x0022,
        )
        struct.pack_into("<H", image, opt_off, PE32_PLUS_MAGIC)
        struct.pack_into("<II", image, dd_off + 16, section_va, len(rsrc))
        struct.pack_into(
            "<8sIIIIIIHHI",
            image,
            opt_off + opt_size,
            b".rsrc\0\0\0",
            len(rsrc),
            section_va,
            len(rsrc),
            rsrc_ptr,
            0,
            0,
            0,
            0,
            0x4000_0040,
        )
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "rsrc_dd_outside_opt_header.exe"
            pe_path.write_bytes(bytes(image) + rsrc)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), self.ico_bytes)
            self.assertIn("truncated PE data directory", str(ctx.exception))

    def test_rejects_resource_span_extending_one_byte_past_eof(self) -> None:
        pe = bytearray(_make_pe_from_parts(self.base_icons, bytes(self.base_group)))
        opt_off = 0x40 + 24
        dd_off = opt_off + 112
        sec_off = opt_off + 240
        rsrc_size = struct.unpack_from("<I", pe, dd_off + 20)[0]
        struct.pack_into("<I", pe, dd_off + 20, rsrc_size + 1)
        struct.pack_into("<I", pe, sec_off + 8, rsrc_size + 1)
        struct.pack_into("<I", pe, sec_off + 16, rsrc_size + 1)
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "rsrc_one_byte_past_eof.exe"
            pe_path.write_bytes(bytes(pe))
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), self.ico_bytes)
            self.assertIn("RVA 0x1000 out of raw section", str(ctx.exception))

    def test_rejects_ico_with_nonzero_reserved_field(self) -> None:
        bad_ico = struct.pack("<H", 1) + self.ico_bytes[2:]
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "valid.exe"
            pe_path.write_bytes(_make_pe_from_parts(self.base_icons, bytes(self.base_group)))
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), bad_ico)
            self.assertIn("ICO idReserved is 1, expected 0", str(ctx.exception))

    def test_rejects_ico_with_non_icon_type(self) -> None:
        bad_ico = self.ico_bytes[:2] + struct.pack("<H", 2) + self.ico_bytes[4:]
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "valid.exe"
            pe_path.write_bytes(_make_pe_from_parts(self.base_icons, bytes(self.base_group)))
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), bad_ico)
            self.assertIn("ICO idType is 2, expected 1 (icon)", str(ctx.exception))

    def test_rejects_zero_frame_ico_with_zero_count_group(self) -> None:
        empty_ico = struct.pack("<HHH", 0, 1, 0)
        empty_group = struct.pack("<HHH", 0, 1, 0)
        pe_bytes = _make_pe_from_parts([], empty_group)
        with tempfile.TemporaryDirectory() as tmp:
            pe_path = Path(tmp) / "zero_frames.exe"
            pe_path.write_bytes(pe_bytes)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(pe_path.read_bytes(), empty_ico)
            self.assertIn("ICO idCount is 0, expected at least 1 frame", str(ctx.exception))

    def test_distinguishes_incomplete_ico_directory_and_frame_bytes(self) -> None:
        pe = _make_pe_from_parts(self.base_icons, bytes(self.base_group))
        size, offset = struct.unpack_from("<II", self.ico_bytes, 6 + 8)
        for ico, diagnostic in (
            (self.ico_bytes[:6], "ICO directory truncated"),
            (self.ico_bytes[: offset + size - 1], "ICO frame 0 is out of range"),
        ):
            with self.subTest(diagnostic=diagnostic):
                with self.assertRaisesRegex(IconVerificationError, diagnostic):
                    verify_pe_icons.verify_pe(pe, ico)

    def test_checks_machine_version_and_sequential_icon_ids(self) -> None:
        pe_aarch64 = _make_pe_from_parts(self.base_icons, bytes(self.base_group), machine=0xAA64)
        no_version = _make_pe_from_parts(
            self.base_icons, bytes(self.base_group), include_version=False
        )
        non_seq_group = bytearray(self.base_group)
        struct.pack_into("<H", non_seq_group, 18, 10)
        non_seq_icons = [(10, LANG_EN_US, self.frames[0][5])] + self.base_icons[1:]
        pe_non_seq = _make_pe_from_parts(non_seq_icons, bytes(non_seq_group))
        no_rsrc = build_synthetic_pe([], include_rsrc=False)

        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            arm64_path = tmp_dir / "arm64.exe"
            arm64_path.write_bytes(pe_aarch64)
            verify_pe_icons.verify_pe(
                arm64_path.read_bytes(), self.ico_bytes, expected_machine=0xAA64, check_version=True
            )
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(arm64_path.read_bytes(), self.ico_bytes, expected_machine=0x8664)
            self.assertIn("wrong PE machine 0xaa64, expected 0x8664", str(ctx.exception))

            no_ver_path = tmp_dir / "no_version.exe"
            no_ver_path.write_bytes(no_version)
            verify_pe_icons.verify_pe(no_ver_path.read_bytes(), self.ico_bytes, check_version=False)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(no_ver_path.read_bytes(), self.ico_bytes, check_version=True)
            self.assertIn("missing RT_VERSION", str(ctx.exception))

            non_seq_path = tmp_dir / "non_seq.exe"
            non_seq_path.write_bytes(pe_non_seq)
            verify_pe_icons.verify_pe(non_seq_path.read_bytes(), self.ico_bytes, check_version=False)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(non_seq_path.read_bytes(), self.ico_bytes, check_version=True)
            self.assertIn("RT_ICON 1 mismatch", str(ctx.exception))

            no_rsrc_path = tmp_dir / "no_rsrc.exe"
            no_rsrc_path.write_bytes(no_rsrc)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(no_rsrc_path.read_bytes(), self.ico_bytes)
            self.assertIn("missing PE .rsrc directory", str(ctx.exception))

            no_ffi_pe = build_synthetic_pe(
                [
                    (RT_ICON, sorted(self.base_icons, key=lambda item: item[0])),
                    (RT_GROUP_ICON, [(1, LANG_EN_US, bytes(self.base_group))]),
                    (RT_VERSION, [(1, LANG_EN_US, "proxenos.exe\0".encode("utf-16le"))]),
                ]
            )
            no_ffi_path = tmp_dir / "no_ffi.exe"
            no_ffi_path.write_bytes(no_ffi_pe)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(no_ffi_path.read_bytes(), self.ico_bytes, check_version=True)
            self.assertIn("missing VS_FIXEDFILEINFO", str(ctx.exception))

            no_orig_pe = build_synthetic_pe(
                [
                    (RT_ICON, sorted(self.base_icons, key=lambda item: item[0])),
                    (RT_GROUP_ICON, [(1, LANG_EN_US, bytes(self.base_group))]),
                    (RT_VERSION, [(1, LANG_EN_US, struct.pack("<I", VS_FFI_SIGNATURE))]),
                ]
            )
            no_orig_path = tmp_dir / "no_orig.exe"
            no_orig_path.write_bytes(no_orig_pe)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(no_orig_path.read_bytes(), self.ico_bytes, check_version=True)
            self.assertIn("missing OriginalFilename", str(ctx.exception))

            bad_mz_path = tmp_dir / "bad_mz.exe"
            bad_mz_path.write_bytes(b"NOPE" * 32)
            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(bad_mz_path.read_bytes(), self.ico_bytes)
            self.assertIn("missing MZ header", str(ctx.exception))

            with self.assertRaises(IconVerificationError) as ctx:
                verify_pe_icons.verify_pe(arm64_path.read_bytes(), b"short")
            self.assertIn("ICO is truncated", str(ctx.exception))

    def write_release_fixtures(self, checkout: Path) -> tuple[Path, Path]:
        ico_path = checkout / "assets/proxenos.ico"
        ico_path.parent.mkdir(parents=True)
        ico_path.write_bytes(self.ico_bytes)
        amd64 = checkout / "dist/proxenos_x86_64-pc-windows-gnu/proxenos.exe"
        arm64 = checkout / "dist/proxenos_aarch64-pc-windows-gnullvm/proxenos.exe"
        for binary, machine in ((amd64, 0x8664), (arm64, 0xAA64)):
            binary.parent.mkdir(parents=True)
            binary.write_bytes(
                _make_pe_from_parts(self.base_icons, bytes(self.base_group), machine=machine)
            )
        return amd64, arm64

    def test_cli_isolated_mode_verifies_both_binaries_relative_to_script(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp) / "checkout"
            amd64, arm64 = self.write_release_fixtures(checkout)
            script = checkout / "scripts/verify_pe_icons.py"
            script.parent.mkdir()
            shutil.copyfile(VERIFIER_PATH, script)
            cmd = [sys.executable, "-I", str(script)]

            ok = subprocess.run(cmd, cwd=tmp, capture_output=True, text=True, check=False)
            self.assertEqual(ok.returncode, 0, msg=ok.stderr)
            self.assertEqual(ok.stdout, "")
            self.assertEqual(ok.stderr, "")

            arm64.write_bytes(amd64.read_bytes())
            fail = subprocess.run(cmd, cwd=tmp, capture_output=True, text=True, check=False)
            self.assertEqual(fail.returncode, 1)
            self.assertEqual(fail.stdout, "")
            self.assertIn("wrong PE machine 0x8664, expected 0xaa64", fail.stderr)

    def test_cli_rejects_file_arguments(self) -> None:
        with mock.patch.object(sys, "argv", [str(VERIFIER_PATH), "example.exe"]):
            with redirect_stderr(io.StringIO()) as stderr:
                with self.assertRaises(SystemExit) as failure:
                    runpy.run_path(str(VERIFIER_PATH), run_name="__main__")
        self.assertEqual(failure.exception.code, 2)
        self.assertIn("unrecognized arguments: example.exe", stderr.getvalue())

    def test_main_reports_missing_and_non_file_release_artifacts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp)
            _, arm64 = self.write_release_fixtures(checkout)
            script = checkout / "scripts/verify_pe_icons.py"
            with mock.patch.object(verify_pe_icons, "__file__", str(script)):
                self.assertEqual(verify_pe_icons.main([]), 0)

                arm64.unlink()
                with redirect_stderr(io.StringIO()) as missing_error:
                    self.assertEqual(verify_pe_icons.main([]), 1)
                self.assertIn("proxenos_aarch64-pc-windows-gnullvm", missing_error.getvalue())

                arm64.mkdir()
                with redirect_stderr(io.StringIO()) as directory_error:
                    self.assertEqual(verify_pe_icons.main([]), 1)
                self.assertIn("expected a regular file", directory_error.getvalue())

    def test_extracts_powershell_verifier_from_release_workflow(self) -> None:
        ps1 = extract_powershell_verifier(RELEASE_YML_PATH)
        self.assertTrue(ps1.startswith("$dirFlag = [uint32]2147483648\n"))
        self.assertIn("function Assert-ProxenosIconGroup(", ps1)
        self.assertTrue(ps1.rstrip().endswith("}"))

    def test_write_fixtures_cli_writes_manifest_pe_files_and_ps1(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "fixtures"
            proc = subprocess.run(
                [sys.executable, "-I", str(Path(__file__).resolve()), "--write-fixtures", str(out_dir)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            manifest = json.loads((out_dir / "manifest.json").read_text(encoding="utf-8"))
            self.assertTrue((out_dir / "Assert-ProxenosIconGroup.ps1").is_file())
            for entry in manifest:
                self.assertTrue((out_dir / entry["file"]).is_file())


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--write-fixtures":
        write_shared_fixtures(Path(sys.argv[2]))
    else:
        unittest.main()
