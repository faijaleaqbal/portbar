// The PE resource is generated only on the native Windows CI host.
// No runtime icon file or additional runtime dependency.
#[cfg(windows)]
fn main() {
    use std::{fs, path::PathBuf};
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let sizes = [16u32, 24, 32, 48, 64, 128];
    let mut header = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut pixels = Vec::new();
    for n in sizes {
        let mut dib = Vec::new();
        for x in [40u32, n, n * 2] {
            dib.extend(x.to_le_bytes());
        }
        dib.extend(1u16.to_le_bytes());
        dib.extend(32u16.to_le_bytes());
        for x in [0u32, n * n * 4, 0, 0, 0, 0] {
            dib.extend(x.to_le_bytes());
        }
        for y in (0..n).rev() {
            for x in 0..n {
                // Multisample edges; dark rounded tile with a clean 2x2 dot-grid mark.
                let mut rgba = [0u32; 4];
                for sy in 0..4 {
                    for sx in 0..4 {
                        let u = (x as f32 + (sx as f32 + 0.5) / 4.0) / n as f32;
                        let v = (y as f32 + (sy as f32 + 0.5) / 4.0) / n as f32;
                        let dx = (u - 0.5).abs() - 0.30;
                        let dy = (v - 0.5).abs() - 0.30;
                        let inside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) < 0.16;
                        let mut c = if inside {
                            [22u32, 29, 40, 255]
                        } else {
                            [0, 0, 0, 0]
                        };
                        for (cx, cy, color) in [
                            (0.32f32, 0.32f32, [233, 245, 246, 255]),
                            (0.68, 0.32, [107, 234, 192, 255]),
                            (0.32, 0.68, [107, 234, 192, 255]),
                            (0.68, 0.68, [233, 245, 246, 255]),
                        ] {
                            if (u - cx).hypot(v - cy) < 0.112 {
                                c = color;
                            }
                        }
                        for i in 0..4 {
                            rgba[i] += c[i];
                        }
                    }
                }
                dib.extend([
                    (rgba[2] / 16) as u8,
                    (rgba[1] / 16) as u8,
                    (rgba[0] / 16) as u8,
                    (rgba[3] / 16) as u8,
                ]);
            }
        }
        let mask_stride = ((n + 31) / 32) * 4;
        dib.resize(dib.len() + (mask_stride * n) as usize, 0);
        let offset = 6 + sizes.len() * 16 + pixels.len();
        header.extend([n as u8, n as u8, 0, 0]);
        header.extend(1u16.to_le_bytes());
        header.extend(32u16.to_le_bytes());
        header.extend((dib.len() as u32).to_le_bytes());
        header.extend((offset as u32).to_le_bytes());
        pixels.extend(dib);
    }
    header.extend(pixels);
    let icon = out.join("portbar.ico");
    fs::write(&icon, header).expect("generate icon");
    let icon_path = icon.to_string_lossy().replace('\\', "\\\\");
    let resource = out.join("portbar.rc");
    let version = env!("CARGO_PKG_VERSION");
    let version_numbers = version.replace('.', ",");
    fs::write(
        &resource,
        format!(
            r#"
1 ICON "{icon_path}"
1 VERSIONINFO
 FILEVERSION {version_numbers},0
 PRODUCTVERSION {version_numbers},0
 FILEOS 0x40004
 FILETYPE 0x1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "FileDescription", "Portbar for Windows\0"
   VALUE "ProductName", "Portbar\0"
   VALUE "FileVersion", "{version}\0"
   VALUE "OriginalFilename", "portbar.exe\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"#
        ),
    )
    .expect("generate resource");
    embed_resource::compile(resource, embed_resource::NONE);
    println!("cargo:rerun-if-changed=build.rs");
}
#[cfg(not(windows))]
fn main() {}
