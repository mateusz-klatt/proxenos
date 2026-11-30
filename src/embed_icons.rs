//! Plans the files and Cargo directives `build.rs` emits for MCP icons and Windows resources.
//!
//! `build.rs` only reads the process environment and applies this plan. The crate's unit tests
//! compile this module and drive both the Windows and non-Windows plans, so the coverage run
//! measures the logic on every host. A Windows plan does not require a Windows host.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::winres::{self, CoffArch, VersionInfo};

const SVG_DECLARATION: &str = "pub const SVG_DATA_URI: &str = \"data:image/svg+xml;base64,";
const PNG_DECLARATION: &str = "pub const PNG_64_DATA_URI: &str = \"data:image/png;base64,";
const DECLARATION_END: &str = "\";\n";

/// Inputs that change the generated icons or the Windows version resource.
pub struct Inputs<'a> {
    pub out_dir: &'a Path,
    pub windows: bool,
    pub target_arch: &'a str,
    pub version: &'a str,
    pub description: &'a str,
    pub license: &'a str,
}

/// Directives for Cargo and files to write under [`Inputs::out_dir`].
#[derive(Debug)]
pub struct Planned {
    pub directives: Vec<String>,
    pub files: Vec<(PathBuf, Vec<u8>)>,
}

/// Files the build reads. Cargo does not track `#[path]` modules or `CARGO_PKG_*` values that
/// come from the manifest, so each of these is named in a `rerun-if-changed` directive.
pub fn tracked_inputs() -> &'static [&'static str] {
    &[
        "assets/proxenos.svg",
        "assets/proxenos.ico",
        "src/winres.rs",
        "src/embed_icons.rs",
        "Cargo.toml",
    ]
}

/// Builds the icon plan from already-loaded asset bytes.
///
/// On Windows, `description` and `license` are stored in the version resource. A value the
/// resource header cannot represent fails the plan, which fails the build.
pub fn plan(inputs: &Inputs<'_>, svg: &[u8], ico: &[u8]) -> Result<Planned, String> {
    let mut directives = Vec::new();
    for path in tracked_inputs() {
        directives.push(format!("cargo::rerun-if-changed={path}"));
    }
    for var in [
        "CARGO_PKG_VERSION",
        "CARGO_PKG_DESCRIPTION",
        "CARGO_PKG_LICENSE",
    ] {
        directives.push(format!("cargo::rerun-if-env-changed={var}"));
    }

    let entries = winres::parse_ico(ico)?;
    let png_64 = winres::find_png_frame(&entries, 64, 64)?;
    let mut mcp_icons = reserve_icon_source(svg.len(), png_64.len())?;
    mcp_icons.push_str(SVG_DECLARATION);
    winres::push_base64(&mut mcp_icons, svg);
    mcp_icons.push_str(DECLARATION_END);
    mcp_icons.push_str(PNG_DECLARATION);
    winres::push_base64(&mut mcp_icons, png_64);
    mcp_icons.push_str(DECLARATION_END);
    let mut files = vec![(inputs.out_dir.join("mcp_icons.rs"), mcp_icons.into_bytes())];

    if inputs.windows {
        let arch = CoffArch::from_cargo_arch(inputs.target_arch)?;
        let info = VersionInfo {
            version: inputs.version,
            product_name: "Proxenos",
            company_name: "Mateusz Klatt",
            file_description: inputs.description,
            internal_name: "proxenos",
            original_filename: "proxenos.exe",
            legal_copyright: inputs.license,
        };
        let object = winres::build_rsrc_coff(arch, ico, &info)?;
        files.push((inputs.out_dir.join("proxenos-resources.o"), object));
        // The `proxenos` binary names this object from a `#[link]` attribute that is absent
        // when that binary is built as its unit-test executable. A search path alone does not
        // link the object into any other crate.
        directives.push(format!(
            "cargo::rustc-link-search=native={}",
            inputs.out_dir.display()
        ));
    }

    Ok(Planned { directives, files })
}

fn reserve_icon_source(svg_len: usize, png_len: usize) -> Result<String, String> {
    let svg_len = winres::base64_len(svg_len)?;
    let png_len = winres::base64_len(png_len)?;
    let declaration_len = SVG_DECLARATION.len() + PNG_DECLARATION.len() + 2 * DECLARATION_END.len();
    let len = svg_len
        .checked_add(png_len)
        .and_then(|len| len.checked_add(declaration_len))
        .ok_or("MCP icon source length does not fit in a usize")?;
    let mut source = String::new();
    source
        .try_reserve(len)
        .map_err(|error| format!("reserve MCP icon source ({len} bytes): {error}"))?;
    Ok(source)
}

/// Writes the planned files, then the Cargo directives.
pub fn apply(planned: &Planned, stdout: &mut dyn Write) -> Result<(), String> {
    for (path, bytes) in &planned.files {
        std::fs::write(path, bytes)
            .map_err(|error| format!("write {}: {error}", path.display()))?;
    }
    for directive in &planned.directives {
        writeln!(stdout, "{directive}")
            .map_err(|error| format!("write cargo directive: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::winres::{self, CoffArch, VersionInfo};

    const SVG: &[u8] = include_bytes!("../assets/proxenos.svg");
    const ICO: &[u8] = include_bytes!("../assets/proxenos.ico");

    fn inputs<'a>(out_dir: &'a Path, windows: bool, arch: &'a str) -> Inputs<'a> {
        Inputs {
            out_dir,
            windows,
            target_arch: arch,
            version: "0.1.0",
            description: "MCP delegation between coding-agent CLIs",
            license: "Apache-2.0",
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("proxenos-embed-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("temp dir");
        path
    }

    #[test]
    fn non_windows_plan_emits_icon_uris_and_tracks_the_manifest() {
        let out_dir = temp_dir("host");
        let planned = plan(&inputs(&out_dir, false, "x86_64"), SVG, ICO).expect("plan");
        assert_eq!(
            planned.directives,
            vec![
                "cargo::rerun-if-changed=assets/proxenos.svg".to_string(),
                "cargo::rerun-if-changed=assets/proxenos.ico".to_string(),
                "cargo::rerun-if-changed=src/winres.rs".to_string(),
                "cargo::rerun-if-changed=src/embed_icons.rs".to_string(),
                "cargo::rerun-if-changed=Cargo.toml".to_string(),
                "cargo::rerun-if-env-changed=CARGO_PKG_VERSION".to_string(),
                "cargo::rerun-if-env-changed=CARGO_PKG_DESCRIPTION".to_string(),
                "cargo::rerun-if-env-changed=CARGO_PKG_LICENSE".to_string(),
            ]
        );
        assert!(
            planned
                .directives
                .iter()
                .all(|directive| !directive.contains("rustc-link-arg")),
            "the resource object is not passed as a link arg"
        );
        assert_eq!(planned.files.len(), 1);
        assert_eq!(planned.files[0].0, out_dir.join("mcp_icons.rs"));
        let text = String::from_utf8(planned.files[0].1.clone()).expect("utf-8");
        let entries = winres::parse_ico(ICO).expect("ico");
        let png = winres::find_png_frame(&entries, 64, 64).expect("png");
        let mut svg_uri = String::from("data:image/svg+xml;base64,");
        winres::push_base64(&mut svg_uri, SVG);
        let mut png_uri = String::from("data:image/png;base64,");
        winres::push_base64(&mut png_uri, png);
        assert_eq!(
            text,
            format!(
                "pub const SVG_DATA_URI: &str = {svg_uri:?};\npub const PNG_64_DATA_URI: &str = {png_uri:?};\n"
            )
        );

        let mut stdout = Vec::new();
        apply(&planned, &mut stdout).expect("apply");
        let mut expected = planned.directives.join("\n").into_bytes();
        expected.push(b'\n');
        assert_eq!(stdout, expected);
        assert_eq!(
            std::fs::read(out_dir.join("mcp_icons.rs")).expect("written"),
            planned.files[0].1
        );
        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn icon_source_rejects_unrepresentable_base64_and_source_lengths() {
        let err = reserve_icon_source(usize::MAX, 0).expect_err("base64 length overflows");
        assert!(err.starts_with("base64 output length"), "{err}");

        let input_len = (usize::MAX / 8) * 3;
        let err = reserve_icon_source(input_len, input_len).expect_err("declarations overflow");
        assert_eq!(err, "MCP icon source length does not fit in a usize");

        let input_len = (isize::MAX as usize / 8) * 3;
        let err = reserve_icon_source(input_len, input_len).expect_err("source exceeds isize::MAX");
        assert!(err.starts_with("reserve MCP icon source"), "{err}");
    }

    #[test]
    fn windows_plan_writes_the_resource_object_for_each_supported_arch() {
        let description = "MCP delegation between coding-agent CLIs";
        let license = "Apache-2.0";
        for (arch_name, arch) in [
            ("x86", CoffArch::X86),
            ("x86_64", CoffArch::X86_64),
            ("aarch64", CoffArch::Aarch64),
        ] {
            let out_dir = temp_dir(arch_name);
            let mut spec = inputs(&out_dir, true, arch_name);
            spec.description = description;
            spec.license = license;
            let planned = plan(&spec, SVG, ICO).expect("plan");
            assert_eq!(
                planned.directives.last().map(String::as_str),
                Some(format!(
                    "cargo::rustc-link-search=native={}",
                    out_dir.display()
                ))
                .as_deref()
            );
            assert!(
                planned
                    .directives
                    .iter()
                    .any(|directive| directive == "cargo::rerun-if-changed=Cargo.toml")
            );
            assert_eq!(planned.files.len(), 2);
            let info = VersionInfo {
                version: "0.1.0",
                product_name: "Proxenos",
                company_name: "Mateusz Klatt",
                file_description: description,
                internal_name: "proxenos",
                original_filename: "proxenos.exe",
                legal_copyright: license,
            };
            assert_eq!(
                planned.files[1].1,
                winres::build_rsrc_coff(arch, ICO, &info).expect("coff")
            );

            let mut edited = spec;
            edited.description = "a different description";
            let changed = plan(&edited, SVG, ICO).expect("plan");
            assert_ne!(
                planned.files[1].1, changed.files[1].1,
                "the version resource must change when the manifest description changes"
            );
            let _ = std::fs::remove_dir_all(&out_dir);
        }
    }

    #[test]
    fn windows_plan_rejects_an_unsupported_arch_a_bad_icon_and_an_unrepresentable_description() {
        let out_dir = temp_dir("errors");
        let err = plan(&inputs(&out_dir, true, "riscv64"), SVG, ICO).expect_err("unsupported arch");
        assert!(
            err.contains("unsupported Windows COFF architecture"),
            "{err}"
        );

        let err = plan(&inputs(&out_dir, true, "x86_64"), SVG, b"not-an-ico").expect_err("bad ico");
        assert!(err.contains("ICO"), "{err}");

        let tiny = {
            let mut bytes = vec![0, 0, 1, 0, 1, 0];
            bytes.extend_from_slice(&[16, 16, 0, 0]);
            bytes.extend_from_slice(&1_u16.to_le_bytes());
            bytes.extend_from_slice(&32_u16.to_le_bytes());
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            bytes.extend_from_slice(&22_u32.to_le_bytes());
            bytes.push(0);
            bytes
        };
        let err = plan(&inputs(&out_dir, true, "x86_64"), SVG, &tiny).expect_err("no png frame");
        assert!(err.contains("no 64x64 PNG frame"), "{err}");

        let mut spec = inputs(&out_dir, true, "x86_64");
        let description = "d".repeat(33_000);
        spec.description = &description;
        let err = plan(&spec, SVG, ICO).expect_err("description does not fit");
        assert!(err.contains("does not fit in a u16"), "{err}");

        let host = plan(&inputs(&out_dir, false, "riscv64"), SVG, ICO).expect("host ignores arch");
        assert_eq!(host.files.len(), 1);
        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn apply_reports_a_file_that_cannot_be_written_and_a_closed_directive_stream() {
        let out_dir = temp_dir("apply");
        let blocker = out_dir.join("not-a-directory");
        std::fs::write(&blocker, b"x").expect("blocker");
        let planned = plan(&inputs(&blocker, false, "x86_64"), SVG, ICO).expect("plan");
        let err = apply(&planned, &mut Vec::new()).expect_err("parent is a file");
        assert!(err.contains("mcp_icons.rs"), "{err}");

        let writable = plan(&inputs(&out_dir, false, "x86_64"), SVG, ICO).expect("plan");
        let (reader, mut writer) = std::io::pipe().expect("directive pipe");
        drop(reader);
        let err = apply(&writable, &mut writer).expect_err("closed directive stream");
        assert!(err.starts_with("write cargo directive:"), "{err}");
        assert!(
            err.contains("os error"),
            "a closed directive stream reports the operating-system write error: {err}"
        );
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
