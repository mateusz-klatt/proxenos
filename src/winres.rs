//! Pure-Rust Windows COFF `.rsrc` resource builder and asset helpers.
//!
//! Used by `build.rs` to generate:
//! - base64 data URIs for the MCP `serverInfo.icons` field on every platform, and
//! - a deterministic COFF `.rsrc` object file (`RT_ICON`, `RT_GROUP_ICON`, and `RT_VERSION`)
//!   linked into `proxenos.exe` on Windows targets without calling `rc.exe`, `windres`, or a C
//!   compiler.
//!
//! Also compiled under `#[cfg(test)]` in the crate so every line is covered and verified on every
//! platform. Counts, lengths and offsets that do not fit in their COFF or version-info fields are
//! errors. The writer does not emit COFF extended relocations: more than 65535 relocations fail
//! the build instead of being truncated. The relocation count (one per icon image, plus the group
//! and version resources), the COFF sizes and the host buffer limit are checked before the
//! `.rsrc` section buffer is allocated. These checks do not budget memory: a valid icon set
//! is written in full.

/// Windows resource type for an individual icon image (`RT_ICON`).
pub const RT_ICON: u16 = 3;
/// Windows resource type for an icon directory (`RT_GROUP_ICON`).
pub const RT_GROUP_ICON: u16 = 14;
/// Windows resource type for version metadata (`RT_VERSION`).
pub const RT_VERSION: u16 = 16;
/// US English language ID (`MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US)`).
pub const LANG_EN_US: u16 = 0x0409;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const COFF_HEADER_LEN: usize = 20;
const SECTION_HEADER_LEN: usize = 40;
const DIR_HEADER_LEN: usize = 16;
const DIR_ENTRY_LEN: usize = 8;
const DATA_ENTRY_LEN: usize = 16;
const RELOC_LEN: usize = 10;
const DIR_FLAG: u32 = 0x8000_0000;
const IMAGE_SCN_RSRC: u32 = 0x4030_0040; // CNT_INITIALIZED_DATA | MEM_READ | ALIGN_4BYTES
const IMAGE_SYM_CLASS_STATIC: u8 = 3;
const VS_FFI_SIGNATURE: u32 = 0xFEEF_04BD;
const VS_FFI_STRUCVERSION: u32 = 0x0001_0000;
const VS_FFI_FILEFLAGSMASK: u32 = 0x0000_003F;
const VS_FF_PRERELEASE: u32 = 0x0000_0002;
const VOS_NT_WINDOWS32: u32 = 0x0004_0004;
const VFT_APP: u32 = 0x0000_0001;
const CODEPAGE_UNICODE: u16 = 0x04B0;

/// Windows target architecture supported by the COFF `.rsrc` writer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoffArch {
    X86,
    X86_64,
    Aarch64,
}

impl CoffArch {
    pub fn from_cargo_arch(arch: &str) -> Result<Self, String> {
        match arch {
            "x86" => Ok(Self::X86),
            "x86_64" => Ok(Self::X86_64),
            "aarch64" => Ok(Self::Aarch64),
            other => Err(format!("unsupported Windows COFF architecture: {other}")),
        }
    }

    fn machine(self) -> u16 {
        match self {
            Self::X86 => 0x014C,
            Self::X86_64 => 0x8664,
            Self::Aarch64 => 0xAA64,
        }
    }

    fn addr32nb_reloc(self) -> u16 {
        match self {
            Self::X86 => 0x0007,
            Self::X86_64 => 0x0003,
            Self::Aarch64 => 0x0002,
        }
    }
}

/// One parsed icon image from a Windows `.ico` container.
#[derive(Debug, Eq, PartialEq)]
pub struct IcoEntry<'a> {
    pub width: u8,
    pub height: u8,
    pub color_count: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub data: &'a [u8],
}

/// Metadata written into the Windows `VS_VERSION_INFO` resource.
pub struct VersionInfo<'a> {
    pub version: &'a str,
    pub product_name: &'a str,
    pub company_name: &'a str,
    pub file_description: &'a str,
    pub internal_name: &'a str,
    pub original_filename: &'a str,
    pub legal_copyright: &'a str,
}

/// Parses a Windows `.ico` file and validates every image slice.
pub fn parse_ico(bytes: &[u8]) -> Result<Vec<IcoEntry<'_>>, String> {
    if bytes.len() < 6 {
        return Err("ICO file is truncated before header".into());
    }
    let reserved = read_u16(bytes, 0);
    let ico_type = read_u16(bytes, 2);
    let count = usize::from(read_u16(bytes, 4));
    if reserved != 0 || ico_type != 1 || count == 0 {
        return Err("ICO header is invalid or empty".into());
    }
    let table_end = 6 + count * 16;
    if bytes.len() < table_end {
        return Err("ICO directory table is truncated".into());
    }
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let base = 6 + index * 16;
        let size = read_u32(bytes, base + 8) as usize;
        let offset = read_u32(bytes, base + 12) as usize;
        let end = offset
            .checked_add(size)
            .filter(|&end| size > 0 && offset >= table_end && end <= bytes.len())
            .ok_or_else(|| format!("ICO entry {index} has out-of-range image data"))?;
        entries.push(IcoEntry {
            width: bytes[base],
            height: bytes[base + 1],
            color_count: bytes[base + 2],
            planes: read_u16(bytes, base + 4),
            bit_count: read_u16(bytes, base + 6),
            data: &bytes[offset..end],
        });
    }
    Ok(entries)
}

/// Finds a PNG-encoded icon entry of the requested dimensions inside a parsed `.ico`.
pub fn find_png_frame<'a>(
    entries: &'a [IcoEntry<'a>],
    width: u8,
    height: u8,
) -> Result<&'a [u8], String> {
    entries
        .iter()
        .find(|entry| {
            entry.width == width && entry.height == height && entry.data.starts_with(PNG_SIGNATURE)
        })
        .map(|entry| entry.data)
        .ok_or_else(|| format!("no {width}x{height} PNG frame found in ICO"))
}

/// Length of the padded RFC 4648 base64 encoding, for reserving space before writing.
pub fn base64_len(input_len: usize) -> Result<usize, String> {
    mul_usize(input_len.div_ceil(3), 4, "base64 output length")
}

/// Appends standard RFC 4648 base64 with `=` padding to a buffer reserved by the caller.
pub fn push_base64(out: &mut String, input: &[u8]) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
}

/// Parses `MAJOR.MINOR.PATCH[-prerelease][+build]` into Windows' four-part version tuple.
pub fn parse_semver_quad(version: &str) -> Result<([u16; 4], bool), String> {
    let without_build = version.split('+').next().unwrap_or("");
    let mut split_pre = without_build.splitn(2, '-');
    let core = split_pre.next().unwrap_or("");
    let prerelease = split_pre.next().is_some_and(|pre| !pre.is_empty());
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("invalid SemVer version: {version}"));
    }
    let mut nums = [0_u16; 4];
    for (slot, part) in nums[..3].iter_mut().zip(parts) {
        *slot = part
            .parse::<u16>()
            .map_err(|_| format!("invalid SemVer component {part:?} in {version}"))?;
    }
    Ok((nums, prerelease))
}

/// A field width the COFF, GRPICONDIR, or `VS_VERSION_INFO` layout can store.
fn fits_u16(value: usize, field: &str) -> Result<u16, String> {
    u16::try_from(value).map_err(|_| format!("{field} ({value}) does not fit in a u16"))
}

/// A byte length or file offset the COFF layout can store.
fn fits_u32(value: usize, field: &str) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("{field} ({value}) does not fit in a u32"))
}

fn add_usize(lhs: usize, rhs: usize, field: &str) -> Result<usize, String> {
    lhs.checked_add(rhs)
        .ok_or_else(|| format!("{field} ({lhs} + {rhs}) does not fit in a usize"))
}

fn mul_usize(lhs: usize, rhs: usize, field: &str) -> Result<usize, String> {
    lhs.checked_mul(rhs)
        .ok_or_else(|| format!("{field} ({lhs} * {rhs}) does not fit in a usize"))
}

fn add_u32(lhs: u32, rhs: u32, field: &str) -> Result<u32, String> {
    lhs.checked_add(rhs)
        .ok_or_else(|| format!("{field} ({lhs} + {rhs}) does not fit in a u32"))
}

/// Directory offsets live in the low 31 bits. The high bit marks a subdirectory entry, so an
/// offset at or above `0x8000_0000` cannot be represented.
fn subdirectory_offset(offset: u32) -> Result<u32, String> {
    if offset & DIR_FLAG != 0 {
        return Err(format!(
            "resource directory offset {offset:#x} does not fit below the subdirectory flag"
        ));
    }
    Ok(DIR_FLAG | offset)
}

/// A data-entry offset uses the same 31-bit field with the subdirectory flag clear.
fn data_entry_offset(offset: u32) -> Result<u32, String> {
    if offset & DIR_FLAG != 0 {
        return Err(format!(
            "resource data-entry offset {offset:#x} does not fit below the subdirectory flag"
        ));
    }
    Ok(offset)
}

/// Builds the `RT_GROUP_ICON` (`GRPICONDIR`) resource payload referencing `RT_ICON` IDs `1..=N`.
pub fn build_group_icon(entries: &[IcoEntry<'_>]) -> Result<Vec<u8>, String> {
    let count = fits_u16(entries.len(), "GRPICONDIR.idCount")?;
    let mut out = Vec::new();
    push_u16(&mut out, 0);
    push_u16(&mut out, 1);
    push_u16(&mut out, count);
    for (index, entry) in entries.iter().enumerate() {
        out.push(entry.width);
        out.push(entry.height);
        out.push(entry.color_count);
        out.push(0);
        push_u16(&mut out, entry.planes);
        push_u16(&mut out, entry.bit_count);
        push_u32(
            &mut out,
            fits_u32(entry.data.len(), "GRPICONDIRENTRY.dwBytesInRes")?,
        );
        push_u16(&mut out, fits_u16(index + 1, "GRPICONDIRENTRY.nID")?);
    }
    Ok(out)
}

/// Builds the `RT_VERSION` (`VS_VERSION_INFO`) binary resource payload.
pub fn build_version_info(info: &VersionInfo<'_>) -> Result<Vec<u8>, String> {
    let ([major, minor, patch, build], prerelease) = parse_semver_quad(info.version)?;
    let ver_ms = (u32::from(major) << 16) | u32::from(minor);
    let ver_ls = (u32::from(patch) << 16) | u32::from(build);
    let flags = if prerelease { VS_FF_PRERELEASE } else { 0 };

    let mut fixed = Vec::with_capacity(52);
    for word in [
        VS_FFI_SIGNATURE,
        VS_FFI_STRUCVERSION,
        ver_ms,
        ver_ls,
        ver_ms,
        ver_ls,
        VS_FFI_FILEFLAGSMASK,
        flags,
        VOS_NT_WINDOWS32,
        VFT_APP,
        0,
        0,
        0,
    ] {
        push_u32(&mut fixed, word);
    }

    let strings = [
        ("CompanyName", info.company_name),
        ("FileDescription", info.file_description),
        ("FileVersion", info.version),
        ("InternalName", info.internal_name),
        ("LegalCopyright", info.legal_copyright),
        ("OriginalFilename", info.original_filename),
        ("ProductName", info.product_name),
        ("ProductVersion", info.version),
    ];

    let mut translation = Vec::with_capacity(4);
    push_u16(&mut translation, LANG_EN_US);
    push_u16(&mut translation, CODEPAGE_UNICODE);

    let mut out = Vec::new();
    write_version_node(&mut out, "VS_VERSION_INFO", 0, Some(&fixed), &mut |out| {
        write_version_children(out, &strings, &translation)
    })
    .map(|()| out)
}

fn write_version_children(
    out: &mut Vec<u8>,
    strings: &[(&str, &str)],
    translation: &[u8],
) -> Result<(), String> {
    write_string_file_info(out, strings)?;
    align4(out);
    write_var_file_info(out, translation)
}

fn write_string_file_info(out: &mut Vec<u8>, strings: &[(&str, &str)]) -> Result<(), String> {
    write_version_node(out, "StringFileInfo", 1, None, &mut |out| {
        write_version_node(out, "040904b0", 1, None, &mut |out| {
            write_string_table(out, strings)
        })
    })
}

fn write_string_table(out: &mut Vec<u8>, strings: &[(&str, &str)]) -> Result<(), String> {
    for (index, (key, value)) in strings.iter().enumerate() {
        if index > 0 {
            align4(out);
        }
        write_version_string(out, key, value)?;
    }
    Ok(())
}

fn write_var_file_info(out: &mut Vec<u8>, translation: &[u8]) -> Result<(), String> {
    write_version_node(out, "VarFileInfo", 1, None, &mut |out| {
        write_version_node(out, "Translation", 0, Some(translation), &mut write_nothing)
    })
}

/// One relocation per icon image, plus the group icon and the version resource.
///
/// `IMAGE_SECTION_HEADER.NumberOfRelocations` is a `u16`. A count of 65535 can be stored. This
/// writer does not emit the COFF extended relocation record, so a larger count fails the build
/// instead of being truncated.
fn relocation_limit(icon_count: usize) -> Result<u16, String> {
    let total = add_usize(icon_count, 2, "COFF relocation count")?;
    u16::try_from(total).map_err(|_| {
        format!(
            "COFF .rsrc needs {total} relocations, which exceeds the u16 NumberOfRelocations field; extended relocation encoding is not used"
        )
    })
}

#[derive(Debug)]
struct CoffLocations {
    rsrc_ptr: u32,
    rsrc_size: u32,
    reloc_ptr: u32,
    sym_ptr: u32,
    obj_len: usize,
}

/// COFF pointers for a section of `rsrc_len` bytes and `reloc_count` relocations.
///
/// This is arithmetic only. It does not allocate the section whose size it checks.
fn coff_locations(
    rsrc_len: usize,
    reloc_count: u16,
    max_obj_len: usize,
) -> Result<CoffLocations, String> {
    let header_len = COFF_HEADER_LEN + SECTION_HEADER_LEN;
    let rsrc_ptr = fits_u32(header_len, "COFF PointerToRawData")?;
    let rsrc_size = fits_u32(rsrc_len, "COFF SizeOfRawData")?;
    let reloc_table = mul_usize(usize::from(reloc_count), RELOC_LEN, "COFF relocation table")?;
    let reloc_bytes = fits_u32(reloc_table, "COFF relocation table")?;
    let reloc_ptr = add_u32(rsrc_ptr, rsrc_size, "COFF PointerToRelocations")?;
    let sym_ptr = add_u32(reloc_ptr, reloc_bytes, "COFF PointerToSymbolTable")?;
    let obj_len = usize::try_from(sym_ptr)
        .ok()
        .and_then(|offset| offset.checked_add(18 + 4))
        .filter(|&len| len <= max_obj_len)
        .ok_or_else(|| {
            format!("COFF object size with symbol table at {sym_ptr} exceeds the host buffer limit ({max_obj_len} bytes)")
        })?;
    Ok(CoffLocations {
        rsrc_ptr,
        rsrc_size,
        reloc_ptr,
        sym_ptr,
        obj_len,
    })
}

/// Relocation count, resource layout and COFF pointers for `entries`.
///
/// Owns the group and version payloads. Does not allocate the `.rsrc` section buffer: a directory
/// whose images are one shared slice still fails here on the relocation count, a COFF size, or
/// the host buffer limit before `image × count` bytes are reserved.
#[derive(Debug)]
struct IconCoffPlan {
    reloc_count: u16,
    group_icon: Vec<u8>,
    version_blob: Vec<u8>,
    layout: RsrcLayout,
    locations: CoffLocations,
}

fn plan_icon_coff(
    entries: &[IcoEntry<'_>],
    info: &VersionInfo<'_>,
) -> Result<IconCoffPlan, String> {
    let reloc_count = relocation_limit(entries.len())?;
    let group_icon = build_group_icon(entries)?;
    let version_blob = build_version_info(info)?;
    let icon_items = icon_resource_items(entries)?;
    let group_items = [(1_u16, group_icon.as_slice())];
    let version_items = [(1_u16, version_blob.as_slice())];
    let groups = resource_groups(&icon_items, &group_items, &version_items);
    let layout = layout_rsrc_section(&groups)?;
    let locations = coff_locations(layout.rsrc_len, reloc_count, isize::MAX as usize)?;
    Ok(IconCoffPlan {
        reloc_count,
        group_icon,
        version_blob,
        layout,
        locations,
    })
}

fn icon_resource_items<'a>(entries: &'a [IcoEntry<'a>]) -> Result<Vec<(u16, &'a [u8])>, String> {
    let mut icon_items = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        icon_items.push((fits_u16(index + 1, "RT_ICON id")?, entry.data));
    }
    Ok(icon_items)
}

fn resource_groups<'a>(
    icon_items: &'a [(u16, &'a [u8])],
    group_items: &'a [(u16, &'a [u8])],
    version_items: &'a [(u16, &'a [u8])],
) -> [ResourceGroup<'a>; 3] {
    // Resource types MUST appear in ascending numeric order per the PE/COFF specification.
    [
        ResourceGroup {
            type_id: RT_ICON,
            items: icon_items,
        },
        ResourceGroup {
            type_id: RT_GROUP_ICON,
            items: group_items,
        },
        ResourceGroup {
            type_id: RT_VERSION,
            items: version_items,
        },
    ]
}

/// Builds a deterministic Windows COFF object file containing `.rsrc` with the icon and version
/// resources.
pub fn build_rsrc_coff(
    arch: CoffArch,
    ico_bytes: &[u8],
    info: &VersionInfo<'_>,
) -> Result<Vec<u8>, String> {
    let entries = parse_ico(ico_bytes)?;
    let plan = plan_icon_coff(&entries, info)?;
    let icon_items = icon_resource_items(&entries)?;
    let group_items = [(1_u16, plan.group_icon.as_slice())];
    let version_items = [(1_u16, plan.version_blob.as_slice())];
    let groups = resource_groups(&icon_items, &group_items, &version_items);
    let (rsrc, reloc_offsets) = fill_rsrc_section(&groups, &plan.layout)?;
    let CoffLocations {
        rsrc_ptr,
        rsrc_size,
        reloc_ptr,
        sym_ptr,
        obj_len,
    } = plan.locations;

    let mut obj = Vec::with_capacity(obj_len);
    // IMAGE_FILE_HEADER (20 bytes)
    push_u16(&mut obj, arch.machine());
    push_u16(&mut obj, 1); // NumberOfSections
    push_u32(&mut obj, 0); // TimeDateStamp (deterministic)
    push_u32(&mut obj, sym_ptr);
    push_u32(&mut obj, 1); // NumberOfSymbols
    push_u16(&mut obj, 0); // SizeOfOptionalHeader
    push_u16(&mut obj, 0); // Characteristics

    // IMAGE_SECTION_HEADER (40 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0); // VirtualSize
    push_u32(&mut obj, 0); // VirtualAddress
    push_u32(&mut obj, rsrc_size);
    push_u32(&mut obj, rsrc_ptr);
    push_u32(&mut obj, reloc_ptr);
    push_u32(&mut obj, 0); // PointerToLinenumbers
    push_u16(&mut obj, plan.reloc_count);
    push_u16(&mut obj, 0); // NumberOfLinenumbers
    push_u32(&mut obj, IMAGE_SCN_RSRC);

    // .rsrc raw data
    obj.extend_from_slice(&rsrc);

    // Relocations: one ADDR32NB relocation per IMAGE_RESOURCE_DATA_ENTRY.OffsetToData.
    let reloc_type = arch.addr32nb_reloc();
    for offset in reloc_offsets {
        push_u32(&mut obj, offset);
        push_u32(&mut obj, 0); // SymbolTableIndex (.rsrc)
        push_u16(&mut obj, reloc_type);
    }

    // Symbol table (18 bytes): static section symbol for `.rsrc` (SectionNumber = 1).
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0); // Value
    push_u16(&mut obj, 1); // SectionNumber
    push_u16(&mut obj, 0); // Type
    obj.push(IMAGE_SYM_CLASS_STATIC);
    obj.push(0); // NumberOfAuxSymbols

    // Empty COFF string table (4-byte self-inclusive length).
    push_u32(&mut obj, 4);
    Ok(obj)
}

struct ResourceGroup<'a> {
    type_id: u16,
    items: &'a [(u16, &'a [u8])],
}

/// Directory and payload offsets for `.rsrc`. Numbers only: the section buffer is allocated later.
#[derive(Debug)]
struct RsrcLayout {
    type_dir_offsets: Vec<u32>,
    payload_offsets: Vec<u32>,
    lang_dirs_start: usize,
    data_entries_start: usize,
    rsrc_len: usize,
}

fn layout_rsrc_section(groups: &[ResourceGroup<'_>]) -> Result<RsrcLayout, String> {
    let total_items: usize = groups
        .iter()
        .map(|group| group.items.len())
        .try_fold(0, add_counted)?;

    let type_entries = mul_usize(groups.len(), DIR_ENTRY_LEN, "resource type directory")?;
    let root_len = add_usize(DIR_HEADER_LEN, type_entries, "resource type directory")?;
    let mut type_dir_offsets = Vec::with_capacity(groups.len());
    let mut cursor = root_len;
    for group in groups {
        type_dir_offsets.push(fits_u32(cursor, "resource type directory offset")?);
        let id_entries = mul_usize(group.items.len(), DIR_ENTRY_LEN, "resource id directory")?;
        let dir_len = add_usize(DIR_HEADER_LEN, id_entries, "resource id directory")?;
        cursor = add_usize(cursor, dir_len, "resource directory cursor")?;
    }

    let lang_dirs_start = cursor;
    let lang_dir_len = DIR_HEADER_LEN + DIR_ENTRY_LEN;
    let lang_bytes = mul_usize(total_items, lang_dir_len, "language directories")?;
    let data_entries_start = add_usize(lang_dirs_start, lang_bytes, "language directories")?;
    let data_bytes = mul_usize(total_items, DATA_ENTRY_LEN, "resource data entries")?;
    let payloads_start = add_usize(data_entries_start, data_bytes, "resource data entries")?;

    let mut payload_offsets = Vec::with_capacity(total_items);
    let mut data_cursor = payloads_start;
    for group in groups {
        for (_, payload) in group.items {
            payload_offsets.push(fits_u32(data_cursor, "resource payload offset")?);
            let next = add_usize(data_cursor, payload.len(), "resource payload end")?;
            data_cursor = align4_len(next)?;
        }
    }

    Ok(RsrcLayout {
        type_dir_offsets,
        payload_offsets,
        lang_dirs_start,
        data_entries_start,
        rsrc_len: data_cursor,
    })
}

// Bytes reserved for `.rsrc` by each test thread, recorded before `Vec::with_capacity`.
// A rejected plan must leave its own thread unchanged. Process VmSize cannot say that:
// other tests allocate on other threads at the same time.
#[cfg(test)]
static RSRC_BY_THREAD: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::thread::ThreadId, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
fn note_rsrc_reservation(bytes: usize) {
    let mut reserved = RSRC_BY_THREAD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *reserved.entry(std::thread::current().id()).or_insert(0) += bytes;
}

fn fill_rsrc_section(
    groups: &[ResourceGroup<'_>],
    layout: &RsrcLayout,
) -> Result<(Vec<u8>, Vec<u32>), String> {
    let type_dir_offsets = &layout.type_dir_offsets;
    let payload_offsets = &layout.payload_offsets;
    let lang_dirs_start = layout.lang_dirs_start;
    let data_entries_start = layout.data_entries_start;
    let lang_dir_len = DIR_HEADER_LEN + DIR_ENTRY_LEN;
    let total_items = payload_offsets.len();

    #[cfg(test)]
    note_rsrc_reservation(layout.rsrc_len);
    let mut rsrc = Vec::with_capacity(layout.rsrc_len);
    // Level 1 (Type) directory
    push_dir_header(&mut rsrc, fits_u16(groups.len(), "resource type count")?);
    for (group, &dir_offset) in groups.iter().zip(type_dir_offsets) {
        push_dir_entry(
            &mut rsrc,
            u32::from(group.type_id),
            subdirectory_offset(dir_offset)?,
        );
    }

    // Level 2 (ID) directories
    let mut item_index = 0_usize;
    for group in groups {
        push_dir_header(&mut rsrc, fits_u16(group.items.len(), "resource id count")?);
        for (item_id, _) in group.items {
            let lang_index = mul_usize(item_index, lang_dir_len, "language directory offset")?;
            let lang_at = add_usize(lang_dirs_start, lang_index, "language directory offset")?;
            let lang_offset = fits_u32(lang_at, "language directory offset")?;
            push_dir_entry(
                &mut rsrc,
                u32::from(*item_id),
                subdirectory_offset(lang_offset)?,
            );
            item_index = add_usize(item_index, 1, "resource item index")?;
        }
    }

    // Level 3 (Language) directories
    for idx in 0..total_items {
        push_dir_header(&mut rsrc, 1);
        let data_index = mul_usize(idx, DATA_ENTRY_LEN, "resource data-entry offset")?;
        let data_at = add_usize(data_entries_start, data_index, "resource data-entry offset")?;
        let entry_at = fits_u32(data_at, "resource data-entry offset")?;
        push_dir_entry(
            &mut rsrc,
            u32::from(LANG_EN_US),
            data_entry_offset(entry_at)?,
        );
    }

    // IMAGE_RESOURCE_DATA_ENTRY records
    let mut reloc_offsets = Vec::with_capacity(total_items);
    let mut idx = 0_usize;
    for group in groups {
        for (_, payload) in group.items {
            reloc_offsets.push(fits_u32(rsrc.len(), "relocation offset")?);
            push_u32(&mut rsrc, payload_offsets[idx]); // OffsetToData (relocated via ADDR32NB)
            push_u32(&mut rsrc, fits_u32(payload.len(), "resource payload size")?);
            push_u32(&mut rsrc, 0); // CodePage
            push_u32(&mut rsrc, 0); // Reserved
            idx = add_usize(idx, 1, "resource payload index")?;
        }
    }

    // Raw payloads, 4-byte aligned
    for group in groups {
        for (_, payload) in group.items {
            rsrc.extend_from_slice(payload);
            align4(&mut rsrc);
        }
    }

    Ok((rsrc, reloc_offsets))
}

fn add_counted(total: usize, count: usize) -> Result<usize, String> {
    add_usize(total, count, "resource item count")
}

fn push_dir_header(out: &mut Vec<u8>, id_entries: u16) {
    push_u32(out, 0); // Characteristics
    push_u32(out, 0); // TimeDateStamp
    push_u16(out, 0); // MajorVersion
    push_u16(out, 0); // MinorVersion
    push_u16(out, 0); // NumberOfNamedEntries
    push_u16(out, id_entries);
}

fn push_dir_entry(out: &mut Vec<u8>, id: u32, offset: u32) {
    push_u32(out, id);
    push_u32(out, offset);
}

// `children` is a trait object so every caller shares this one copy. A generic `impl FnMut`
// would monomorphize a copy per closure, and coverage keeps only the best copy: a branch that
// no single copy takes would stay uncovered even though the callers together take it.
fn write_version_node(
    out: &mut Vec<u8>,
    key: &str,
    w_type: u16,
    binary_value: Option<&[u8]>,
    children: &mut dyn FnMut(&mut Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    let start = out.len();
    push_u16(out, 0); // wLength (patched below)
    let value_len = match binary_value {
        Some(value) => fits_u16(value.len(), "version node wValueLength")?,
        None => 0,
    };
    push_u16(out, value_len);
    push_u16(out, w_type);
    push_utf16_nul(out, key);
    align4(out);
    if let Some(value) = binary_value {
        out.extend_from_slice(value);
    }
    let before_children = out.len();
    align4(out);
    let aligned_before_children = out.len();
    children(out)?;
    if out.len() == aligned_before_children {
        out.truncate(before_children);
    }
    let len = fits_u16(out.len() - start, "version node wLength")?;
    out[start..start + 2].copy_from_slice(&len.to_le_bytes());
    Ok(())
}

fn write_nothing(_out: &mut Vec<u8>) -> Result<(), String> {
    Ok(())
}

fn write_version_string(out: &mut Vec<u8>, key: &str, value: &str) -> Result<(), String> {
    let start = out.len();
    let utf16_units = value.encode_utf16().count() + 1;
    // wValueLength is in UTF-16 code units including the terminating NUL.
    let value_len = fits_u16(utf16_units, "version string wValueLength")?;
    let key_bytes = mul_usize(key.encode_utf16().count() + 1, 2, "version string key size")?;
    let key_end = add_usize(start + 6, key_bytes, "version string key end")?;
    let header_len = align4_len(key_end)? - start;
    let value_bytes = usize::from(value_len) * 2;
    let len = add_usize(header_len, value_bytes, "version string wLength")?;
    let len = fits_u16(len, "version string wLength")?;
    push_u16(out, len);
    push_u16(out, value_len);
    push_u16(out, 1); // wType = text
    push_utf16_nul(out, key);
    align4(out);
    push_utf16_nul(out, value);
    Ok(())
}

fn push_utf16_nul(out: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        push_u16(out, unit);
    }
    push_u16(out, 0);
}

fn align4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn align4_len(len: usize) -> Result<usize, String> {
    Ok(add_usize(len, 3, "aligned resource offset")? & !3)
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO_ICO: &[u8] = include_bytes!("../assets/proxenos.ico");
    const REPO_SVG: &[u8] = include_bytes!("../assets/proxenos.svg");

    fn sample_version_info(version: &str) -> VersionInfo<'_> {
        VersionInfo {
            version,
            product_name: "Proxenos",
            company_name: "Mateusz Klatt",
            file_description: "MCP delegation between coding-agent CLIs",
            internal_name: "proxenos",
            original_filename: "proxenos.exe",
            legal_copyright: "Copyright 2026 Example Owner",
        }
    }

    #[test]
    fn coff_arch_maps_supported_architectures_and_rejects_unknown_ones() {
        assert_eq!(CoffArch::from_cargo_arch("x86"), Ok(CoffArch::X86));
        assert_eq!(CoffArch::from_cargo_arch("x86_64"), Ok(CoffArch::X86_64));
        assert_eq!(CoffArch::from_cargo_arch("aarch64"), Ok(CoffArch::Aarch64));
        assert!(CoffArch::from_cargo_arch("riscv64").is_err());

        assert_eq!(CoffArch::X86.machine(), 0x014C);
        assert_eq!(CoffArch::X86_64.machine(), 0x8664);
        assert_eq!(CoffArch::Aarch64.machine(), 0xAA64);
        assert_eq!(CoffArch::X86.addr32nb_reloc(), 0x0007);
        assert_eq!(CoffArch::X86_64.addr32nb_reloc(), 0x0003);
        assert_eq!(CoffArch::Aarch64.addr32nb_reloc(), 0x0002);
    }

    #[test]
    fn parse_ico_reads_checked_in_icon_and_rejects_malformed_inputs() {
        let entries = parse_ico(REPO_ICO).expect("repo ICO parses");
        let dims: Vec<(u8, u8)> = entries.iter().map(|e| (e.width, e.height)).collect();
        assert_eq!(
            dims,
            [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (0, 0)]
        );

        let png64 = find_png_frame(&entries, 64, 64).expect("64x64 PNG frame present");
        assert!(png64.starts_with(PNG_SIGNATURE));
        assert!(find_png_frame(&entries, 16, 16).is_err());

        assert!(parse_ico(&[0, 0, 1]).is_err());
        assert!(parse_ico(&[1, 0, 1, 0, 1, 0]).is_err());
        assert!(parse_ico(&[0, 0, 2, 0, 1, 0]).is_err());
        assert!(parse_ico(&[0, 0, 1, 0, 0, 0]).is_err());
        assert!(parse_ico(&[0, 0, 1, 0, 1, 0, 16, 16]).is_err());

        let mut bad_range = vec![0, 0, 1, 0, 1, 0];
        bad_range.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
        bad_range.extend_from_slice(&4_u32.to_le_bytes());
        bad_range.extend_from_slice(&999_u32.to_le_bytes());
        assert!(parse_ico(&bad_range).is_err());
    }

    #[test]
    fn parse_ico_rejects_images_inside_the_header_or_directory() {
        let mut ico = ico_reusing_one_image(2, &[0xA5]);
        let entries = parse_ico(&ico).expect("image starts exactly at the end of the directory");
        assert_eq!(entries[0].data, &[0xA5]);
        assert_eq!(entries[1].data, &[0xA5]);

        for offset in [0_u32, 37] {
            ico[34..38].copy_from_slice(&offset.to_le_bytes());
            assert_eq!(
                parse_ico(&ico).expect_err("second image points into the ICO metadata"),
                "ICO entry 1 has out-of-range image data"
            );
        }
    }

    #[test]
    fn base64_encode_handles_all_padding_lengths() {
        for (input, expected) in [
            (b"".as_slice(), ""),
            (b"f".as_slice(), "Zg=="),
            (b"fo".as_slice(), "Zm8="),
            (b"foo".as_slice(), "Zm9v"),
            (b"foobar".as_slice(), "Zm9vYmFy"),
        ] {
            let len = base64_len(input.len()).expect("base64 length");
            let mut out = String::with_capacity(len);
            push_base64(&mut out, input);
            assert_eq!(out, expected);
            assert_eq!(out.len(), len);
        }
        assert!(base64_len(REPO_SVG.len()).expect("SVG base64 length") < 400);
    }

    #[test]
    fn parse_semver_quad_handles_release_prerelease_build_and_invalid_versions() {
        assert_eq!(parse_semver_quad("0.1.0"), Ok(([0, 1, 0, 0], false)));
        assert_eq!(
            parse_semver_quad("1.2.3-rc.1+build.9"),
            Ok(([1, 2, 3, 0], true))
        );
        assert!(parse_semver_quad("1.2").is_err());
        assert!(parse_semver_quad("1.2.nope").is_err());
    }

    #[test]
    fn build_version_info_encodes_fixed_info_and_utf16_strings() {
        let info = sample_version_info("1.2.3");
        let release = build_version_info(&info).expect("release version");
        assert_eq!(read_u16(&release, 0) as usize, release.len());
        assert_eq!(read_u16(&release, 2), 52);
        let pre = build_version_info(&sample_version_info("0.2.0-rc.1")).expect("prerelease");
        assert!(pre.windows(4).any(|w| w == VS_FFI_SIGNATURE.to_le_bytes()));
        // VS_FF_PRERELEASE is set in dwFileFlags (offset 28 inside VS_FIXEDFILEINFO).
        let sig_pos = pre
            .windows(4)
            .position(|w| w == VS_FFI_SIGNATURE.to_le_bytes())
            .expect("VS_FIXEDFILEINFO signature");
        assert_eq!(read_u32(&pre, sig_pos + 28), VS_FF_PRERELEASE);
        let rel_sig = release
            .windows(4)
            .position(|w| w == VS_FFI_SIGNATURE.to_le_bytes())
            .expect("VS_FIXEDFILEINFO signature");
        for (name, offset) in [("FileVersion", 8), ("ProductVersion", 16)] {
            assert_eq!(
                [
                    read_u32(&release, rel_sig + offset),
                    read_u32(&release, rel_sig + offset + 4),
                ],
                [0x0001_0002, 0x0003_0000],
                "{name} encodes 1.2.3.0"
            );
        }
        assert_eq!(read_u32(&release, rel_sig + 28), 0);

        let mut needle = Vec::new();
        push_utf16_nul(&mut needle, "proxenos.exe");
        assert!(release.windows(needle.len()).any(|w| w == needle));
        for (key, value) in [
            ("CompanyName", info.company_name),
            ("LegalCopyright", info.legal_copyright),
        ] {
            let mut field = Vec::new();
            write_version_string(&mut field, key, value).expect("version string");
            assert!(release.windows(field.len()).any(|w| w == field), "{key}");
        }
        assert!(build_version_info(&sample_version_info("not-semver")).is_err());
    }

    #[test]
    fn build_rsrc_coff_is_deterministic_and_emits_valid_coff_layout() {
        let info = sample_version_info("0.1.0");
        for arch in [CoffArch::X86, CoffArch::X86_64, CoffArch::Aarch64] {
            let reserved_before = rsrc_section_bytes();
            let obj1 = build_rsrc_coff(arch, REPO_ICO, &info).expect("coff builds");
            let obj2 = build_rsrc_coff(arch, REPO_ICO, &info).expect("coff builds");
            assert_eq!(obj1, obj2, "COFF output must be deterministic");
            let reserved = rsrc_section_bytes() - reserved_before;

            // COFF header
            assert_eq!(read_u16(&obj1, 0), arch.machine());
            assert_eq!(read_u16(&obj1, 2), 1);
            assert_eq!(read_u32(&obj1, 4), 0);
            let sym_ptr = read_u32(&obj1, 8) as usize;
            assert_eq!(read_u32(&obj1, 12), 1);
            assert_eq!(obj1.len(), sym_ptr + 18 + 4);

            // Section header
            assert_eq!(&obj1[20..28], b".rsrc\0\0\0");
            let raw_size = read_u32(&obj1, 36) as usize;
            assert_eq!(
                reserved,
                raw_size * 2,
                "each object reserves the .rsrc section once"
            );
            let raw_ptr = read_u32(&obj1, 40) as usize;
            let reloc_ptr = read_u32(&obj1, 44) as usize;
            let reloc_count = read_u16(&obj1, 52) as usize;
            let planned = plan_icon_coff(&parse_ico(REPO_ICO).expect("repo ICO"), &info)
                .expect("the checked-in icon fits");
            assert_eq!(usize::from(planned.reloc_count), reloc_count);
            assert_eq!(planned.layout.rsrc_len, raw_size);
            assert_eq!(planned.locations.rsrc_size as usize, raw_size);
            assert_eq!(planned.locations.obj_len, obj1.len());
            assert_eq!(planned.locations.rsrc_ptr, raw_ptr as u32);
            assert_eq!(planned.locations.reloc_ptr, reloc_ptr as u32);
            assert_eq!(planned.locations.sym_ptr, sym_ptr as u32);
            assert_eq!(raw_ptr, 60);
            assert_eq!(reloc_ptr, raw_ptr + raw_size);
            assert_eq!(reloc_count, 8); // 6 RT_ICON + 1 RT_GROUP_ICON + 1 RT_VERSION
            assert_eq!(sym_ptr, reloc_ptr + reloc_count * RELOC_LEN);
            assert_eq!(read_u32(&obj1, 56), IMAGE_SCN_RSRC);

            // Every relocation points at an OffsetToData entry inside .rsrc with symbol 0.
            for idx in 0..reloc_count {
                let rbase = reloc_ptr + idx * RELOC_LEN;
                let va = read_u32(&obj1, rbase) as usize;
                assert!(va + 4 <= raw_size);
                assert_eq!(read_u32(&obj1, rbase + 4), 0);
                assert_eq!(read_u16(&obj1, rbase + 8), arch.addr32nb_reloc());
            }

            // Static `.rsrc` symbol and 4-byte empty string table.
            assert_eq!(&obj1[sym_ptr..sym_ptr + 8], b".rsrc\0\0\0");
            assert_eq!(read_u16(&obj1, sym_ptr + 12), 1);
            assert_eq!(obj1[sym_ptr + 16], IMAGE_SYM_CLASS_STATIC);
            assert_eq!(read_u32(&obj1, sym_ptr + 18), 4);

            // Walk the 3-level resource directory inside `.rsrc` and verify every payload.
            let rsrc = &obj1[raw_ptr..raw_ptr + raw_size];
            let entries = parse_ico(REPO_ICO).expect("repo ICO");
            let mut found = std::collections::BTreeMap::new();
            let dir_entries = |off: usize| -> Vec<(u32, u32)> {
                assert_eq!(read_u16(rsrc, off + 12), 0, "no named entries expected");
                let count = usize::from(read_u16(rsrc, off + 14));
                (0..count)
                    .map(|i| {
                        (
                            read_u32(rsrc, off + 16 + i * 8),
                            read_u32(rsrc, off + 20 + i * 8),
                        )
                    })
                    .collect()
            };
            let types = dir_entries(0);
            assert_eq!(
                types.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                [
                    u32::from(RT_ICON),
                    u32::from(RT_GROUP_ICON),
                    u32::from(RT_VERSION)
                ]
            );
            for (type_id, type_next) in types {
                assert_ne!(type_next & DIR_FLAG, 0);
                let items = dir_entries((type_next & !DIR_FLAG) as usize);
                if type_id == u32::from(RT_ICON) {
                    assert!(
                        items.iter().map(|&(id, _)| id).eq(1..=entries.len() as u32),
                        "RT_ICON IDs must be in ascending order from 1"
                    );
                }
                for (item_id, item_next) in items {
                    assert_ne!(item_next & DIR_FLAG, 0);
                    for (lang_id, data_off) in dir_entries((item_next & !DIR_FLAG) as usize) {
                        assert_eq!(data_off & DIR_FLAG, 0);
                        let de = data_off as usize;
                        let payload_off = read_u32(rsrc, de) as usize;
                        let payload_len = read_u32(rsrc, de + 4) as usize;
                        found.insert(
                            (type_id, item_id, lang_id),
                            rsrc[payload_off..payload_off + payload_len].to_vec(),
                        );
                    }
                }
            }
            assert_eq!(found.len(), entries.len() + 2);
            for (i, entry) in entries.iter().enumerate() {
                assert_eq!(
                    found[&(u32::from(RT_ICON), (i + 1) as u32, u32::from(LANG_EN_US))],
                    entry.data
                );
            }
            let group = &found[&(u32::from(RT_GROUP_ICON), 1, u32::from(LANG_EN_US))];
            assert_eq!(group, &build_group_icon(&entries).expect("group icon"));
            for i in 0..entries.len() {
                let grp_entry = 6 + i * 14;
                let ico_entry = 6 + i * 16;
                assert_eq!(group[grp_entry + 2], REPO_ICO[ico_entry + 2], "bColorCount");
                assert_eq!(group[grp_entry + 3], 0, "bReserved");
                assert_eq!(
                    read_u16(group, grp_entry + 4),
                    read_u16(REPO_ICO, ico_entry + 4),
                    "wPlanes"
                );
                assert_eq!(
                    read_u16(group, grp_entry + 6),
                    read_u16(REPO_ICO, ico_entry + 6),
                    "wBitCount"
                );
            }
            assert_eq!(
                found[&(u32::from(RT_VERSION), 1, u32::from(LANG_EN_US))],
                build_version_info(&info).expect("version")
            );
        }

        assert!(build_rsrc_coff(CoffArch::X86_64, b"bad", &info).is_err());
        assert!(build_rsrc_coff(CoffArch::X86_64, REPO_ICO, &sample_version_info("bad")).is_err());
    }

    #[test]
    fn group_icon_rejects_a_count_the_directory_cannot_store() {
        let pixel = [0x11_u8];
        let mut entries = Vec::with_capacity(65_536);
        for _ in 0..65_536 {
            entries.push(IcoEntry {
                width: 1,
                height: 1,
                color_count: 0,
                planes: 1,
                bit_count: 32,
                data: &pixel,
            });
        }
        let err = build_group_icon(&entries).expect_err("65536 images do not fit in idCount");
        assert!(err.contains("GRPICONDIR.idCount"), "{err}");
        assert!(err.contains("65536"), "{err}");
        assert!(err.contains("does not fit in a u16"), "{err}");
    }

    #[test]
    fn version_resource_rejects_lengths_the_u16_header_cannot_store() {
        let mut long_description = sample_version_info("0.1.0");
        let description = "d".repeat(33_000);
        long_description.file_description = &description;
        let err = build_version_info(&long_description)
            .expect_err("a 33000-character description overflows wLength");
        assert!(err.contains("version string wLength"), "{err}");
        assert!(err.contains("does not fit in a u16"), "{err}");

        let mut wide = Vec::new();
        let value = "v".repeat(70_000);
        let err = write_version_string(&mut wide, "FileDescription", &value)
            .expect_err("70000 UTF-16 units do not fit in wValueLength");
        assert!(wide.is_empty(), "a rejected string is not emitted");
        assert!(err.contains("version string wValueLength"), "{err}");

        let blob = vec![0_u8; 70_000];
        let err = write_version_node(
            &mut Vec::new(),
            "VS_VERSION_INFO",
            0,
            Some(&blob),
            &mut write_nothing,
        )
        .expect_err("a 70000-byte binary value does not fit in wValueLength");
        assert!(err.contains("version node wValueLength"), "{err}");

        let err = write_version_node(&mut Vec::new(), "VS_VERSION_INFO", 1, None, &mut |out| {
            out.resize(out.len() + 70_000, 0);
            Ok(())
        })
        .expect_err("a node longer than 65535 bytes does not fit in wLength");
        assert!(err.contains("version node wLength"), "{err}");
    }

    #[test]
    fn version_string_checks_byte_length_before_appending() {
        let mut out = vec![0xA5];
        let mut value = "😀".repeat(16_380);
        value.push('x');
        write_version_string(&mut out, "a", &value).expect("wLength fits exactly");
        assert_eq!(out.len() - 1, usize::from(u16::MAX));
        assert_eq!(read_u16(&out, 1), u16::MAX);
        assert_eq!(read_u16(&out, 3), 32_762);
        assert_eq!(out[11], 0, "padding aligns the UTF-16 value");

        let mut out = vec![0xA5];
        value.push('x');
        let err = write_version_string(&mut out, "a", &value).expect_err("wLength overflows");
        assert_eq!(err, "version string wLength (65537) does not fit in a u16");
        assert_eq!(out, [0xA5]);
    }

    #[test]
    fn coff_rejects_more_relocations_than_the_section_header_can_store() {
        // 65535 icon images plus the group and version resources are 65537 relocations.
        // NumberOfRelocations is a u16, so a wrapping writer would advertise 1.
        let ico = synthetic_ico(65_535);
        let err = build_rsrc_coff(CoffArch::X86_64, &ico, &sample_version_info("0.1.0"))
            .expect_err("65537 relocations must fail the build");
        assert!(err.contains("65537"), "{err}");
        assert!(err.contains("NumberOfRelocations"), "{err}");
        assert!(
            err.contains("extended relocation encoding is not used"),
            "{err}"
        );
    }

    #[test]
    fn relocation_limit_checks_the_sum_before_any_image_bytes_exist() {
        assert_eq!(relocation_limit(6).expect("six icons"), 8);
        assert_eq!(
            relocation_limit(65_535).expect_err("65537 relocations"),
            "COFF .rsrc needs 65537 relocations, which exceeds the u16 NumberOfRelocations field; extended relocation encoding is not used"
        );
        assert_eq!(
            relocation_limit(usize::MAX).expect_err("usize overflow"),
            format!(
                "COFF relocation count ({} + 2) does not fit in a usize",
                usize::MAX
            )
        );
    }

    #[test]
    fn plan_rejects_a_reused_image_past_the_relocation_limit_before_allocating() {
        // A ~1 MiB ICO: the directory is the bulk, and every entry points at one shared image.
        // Copying that image once per entry is hundreds of megabytes. The planner must report
        // the relocation error without reserving that buffer.
        let image = vec![0xA5_u8; 9 * 1024];
        let count = 65_535;
        let ico = ico_reusing_one_image(count, &image);
        assert!(ico.len() < 2 * 1024 * 1024, "ICO is {} bytes", ico.len());
        let entries = parse_ico(&ico).expect("shared-image directory parses");
        assert_eq!(entries.len(), count);
        assert!(entries.iter().all(|entry| {
            entry.data.as_ptr() == entries[0].data.as_ptr() && entry.data.len() == image.len()
        }));
        let proportional = image.len() * count;
        assert!(proportional > 256 * 1024 * 1024);
        let info = sample_version_info("0.1.0");
        let reserved_before = rsrc_section_bytes();
        let err = plan_icon_coff(&entries, &info).expect_err("65537 relocations");
        let built = build_rsrc_coff(CoffArch::X86_64, &ico, &info).expect_err("writer agrees");
        assert_eq!(built, err);
        assert!(err.contains("65537"), "{err}");
        assert!(err.contains("NumberOfRelocations"), "{err}");
        assert!(
            err.contains("extended relocation encoding is not used"),
            "{err}"
        );
        assert!(
            err.len() < image.len(),
            "the error embedded the reused image"
        );
        assert_eq!(
            rsrc_section_bytes(),
            reserved_before,
            "fill_rsrc_section reserved .rsrc; the reused image would be {proportional} bytes"
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn plan_rejects_a_section_whose_coff_size_does_not_fit_before_allocating() {
        // 65533 icons plus the group and version resources are 65535 relocations, which the
        // section header can store. One shared 80000-byte image repeated that many times does
        // not fit in a u32 COFF size. The planner reports that without reserving the product.
        let image = vec![0x3C_u8; 80_000];
        let count = 65_533;
        let ico = ico_reusing_one_image(count, &image);
        let entries = parse_ico(&ico).expect("shared-image directory parses");
        assert_eq!(
            relocation_limit(count).expect("relocation count fits"),
            65_535
        );
        let proportional = image.len() * count;
        assert!(proportional > u32::MAX as usize);
        let info = sample_version_info("0.1.0");
        let reserved_before = rsrc_section_bytes();
        let err = plan_icon_coff(&entries, &info).expect_err("section does not fit");
        let built = build_rsrc_coff(CoffArch::X86_64, &ico, &info).expect_err("writer agrees");
        assert_eq!(built, err);
        assert!(err.contains("resource payload offset"), "{err}");
        assert!(err.contains("does not fit in a u32"), "{err}");
        assert!(
            err.len() < image.len(),
            "the error embedded the reused image"
        );
        assert_eq!(
            rsrc_section_bytes(),
            reserved_before,
            "fill_rsrc_section reserved .rsrc; copying the reused image would reserve {proportional} bytes"
        );
    }

    fn rsrc_section_bytes() -> usize {
        super::RSRC_BY_THREAD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&std::thread::current().id())
            .copied()
            .unwrap_or(0)
    }

    #[test]
    fn coff_locations_rejects_pointers_and_sizes_the_header_cannot_store() {
        let limit = isize::MAX as usize;
        let reloc = coff_locations(u32::MAX as usize - 10, 8, limit)
            .expect_err("PointerToRelocations overflows");
        assert_eq!(
            reloc,
            "COFF PointerToRelocations (60 + 4294967285) does not fit in a u32"
        );

        let symbol = coff_locations(u32::MAX as usize - 100, 65535, limit)
            .expect_err("PointerToSymbolTable overflows");
        assert_eq!(
            symbol,
            "COFF PointerToSymbolTable (4294967255 + 655350) does not fit in a u32"
        );

        #[cfg(target_pointer_width = "64")]
        {
            let raw = coff_locations(u32::MAX as usize + 1, 8, limit)
                .expect_err("SizeOfRawData overflows");
            assert_eq!(raw, "COFF SizeOfRawData (4294967296) does not fit in a u32");
        }
    }

    #[test]
    fn coff_locations_checks_the_final_object_against_the_host_buffer_limit() {
        let limit = i32::MAX as usize;
        let section_len = limit - COFF_HEADER_LEN - SECTION_HEADER_LEN - 8 * RELOC_LEN - 18 - 4;
        let fitting = coff_locations(section_len, 8, limit).expect("object fits a 32-bit buffer");
        assert_eq!(fitting.obj_len, limit);
        let err = coff_locations(section_len + 1, 8, limit).expect_err("object exceeds i32::MAX");
        assert!(err.contains("COFF object size"), "{err}");
        assert!(err.contains("exceeds the host buffer limit"), "{err}");
    }

    #[test]
    fn field_arithmetic_rejects_values_the_coff_fields_cannot_store() {
        let err = add_usize(usize::MAX, 1, "resource offset").expect_err("usize add");
        assert!(err.contains("resource offset"), "{err}");
        assert!(err.contains("does not fit in a usize"), "{err}");

        let err = mul_usize(usize::MAX, 2, "resource table").expect_err("usize mul");
        assert!(err.contains("resource table"), "{err}");

        let err = add_u32(u32::MAX, 1, "COFF PointerToRelocations").expect_err("u32 add");
        assert!(err.contains("PointerToRelocations"), "{err}");
        assert!(err.contains("does not fit in a u32"), "{err}");

        let err = subdirectory_offset(DIR_FLAG).expect_err("high directory offset");
        assert!(err.contains("subdirectory flag"), "{err}");
        assert_eq!(
            subdirectory_offset(16).expect("low directory offset"),
            DIR_FLAG | 16
        );

        let err = data_entry_offset(DIR_FLAG).expect_err("high data-entry offset");
        assert!(err.contains("data-entry offset"), "{err}");
        assert_eq!(data_entry_offset(32).expect("low data-entry offset"), 32);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn fits_u32_rejects_a_length_past_the_field() {
        let too_big = u32::MAX as usize + 1;
        let err = fits_u32(too_big, "resource length").expect_err("u32 length");
        assert!(err.contains("resource length"), "{err}");
        assert!(err.contains("4294967296"), "{err}");
        assert!(err.contains("does not fit in a u32"), "{err}");
    }

    fn ico_reusing_one_image(count: usize, image: &[u8]) -> Vec<u8> {
        let count_u16 = u16::try_from(count).expect("count fits in the ICO directory");
        let data_base = 6 + count * 16;
        let offset = u32::try_from(data_base).expect("image offset fits in u32");
        let size = u32::try_from(image.len()).expect("image length fits in u32");
        let mut bytes = Vec::with_capacity(data_base + image.len());
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&count_u16.to_le_bytes());
        for _ in 0..count {
            bytes.extend_from_slice(&[1, 1, 0, 0]);
            bytes.extend_from_slice(&1_u16.to_le_bytes());
            bytes.extend_from_slice(&32_u16.to_le_bytes());
            bytes.extend_from_slice(&size.to_le_bytes());
            bytes.extend_from_slice(&offset.to_le_bytes());
        }
        bytes.extend_from_slice(image);
        bytes
    }

    fn synthetic_ico(count: u16) -> Vec<u8> {
        let frames = usize::from(count);
        let data_base = 6 + frames * 16;
        let mut bytes = Vec::with_capacity(data_base + frames);
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        for index in 0..frames {
            bytes.extend_from_slice(&[1, 1, 0, 0]);
            bytes.extend_from_slice(&1_u16.to_le_bytes());
            bytes.extend_from_slice(&32_u16.to_le_bytes());
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(data_base + index).unwrap().to_le_bytes());
        }
        bytes.resize(data_base + frames, 0xAB);
        bytes
    }
}
