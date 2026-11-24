fn main() {
    #[cfg(target_os = "windows")]
    windows::embed_resources();
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::{Path, PathBuf};

    const ICON_SIZES: [u32; 4] = [16, 32, 48, 128];

    pub fn embed_resources() {
        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let icons_dir = manifest_dir.join("..").join("mitm-ui").join("extension").join("icons");
        println!("cargo:rerun-if-changed={}", icons_dir.display());

        let ico_path = out_dir.join("mitm-desktop.ico");
        let pngs: Vec<(u32, Vec<u8>)> = ICON_SIZES
            .iter()
            .map(|size| {
                let path = icons_dir.join(format!("icon-{size}.png"));
                let data = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                (*size, data)
            })
            .collect();
        std::fs::write(&ico_path, build_png_ico(&pngs)).expect("write .ico");

        let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
        let mut parts: Vec<u16> = version
            .split(['.', '-', '+'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        parts.resize(4, 0);
        let numeric = parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",");

        // GPUI loads the window/taskbar icon from icon resource ID 1. The application manifest
        // (DPI awareness, Common Controls v6) is already embedded by gpui's `windows-manifest` feature.
        let rc = format!(
            r#"#pragma code_page(65001)
1 ICON "{ico}"

1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "080404b0"
    BEGIN
      VALUE "CompanyName", "arloor"
      VALUE "FileDescription", "MITM Desktop"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "mitm-desktop"
      VALUE "OriginalFilename", "mitm-desktop.exe"
      VALUE "ProductName", "MITM Desktop"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0804, 1200
  END
END
"#,
            ico = rc_path(&ico_path),
        );
        let rc_file = out_dir.join("mitm-desktop.rc");
        std::fs::write(&rc_file, rc).expect("write .rc");
        embed_resource::compile(&rc_file, embed_resource::NONE)
            .manifest_optional()
            .expect("compile Windows resources");
    }

    fn rc_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "\\\\")
    }

    /// Build a Vista+ `.ico` container that stores each size as an embedded PNG.
    fn build_png_ico(pngs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let header_len = 6 + 16 * pngs.len();
        let mut out = Vec::with_capacity(header_len + pngs.iter().map(|(_, d)| d.len()).sum::<usize>());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(pngs.len() as u16).to_le_bytes());

        let mut offset = header_len as u32;
        for (size, data) in pngs {
            let dim = if *size >= 256 { 0 } else { *size as u8 };
            out.push(dim);
            out.push(dim);
            out.push(0);
            out.push(0);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            offset += data.len() as u32;
        }
        for (_, data) in pngs {
            out.extend_from_slice(data);
        }
        out
    }
}
