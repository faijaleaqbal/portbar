//! Rasterize small native tray icons at 32px, no image runtime. GDI resources are freed.
use windows::Win32::{
    Foundation::HANDLE,
    Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HDC,
    },
    UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconKey {
    pub mode: String,
    pub dots: [u8; 4],
    pub count: usize,
}
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];
pub unsafe fn render(key: &IconKey) -> Option<HICON> {
    let mut pix = [0u8; 32 * 32 * 4];
    let mut put = |x: usize, y: usize, rgb: [u8; 3]| {
        if x < 32 && y < 32 {
            let at = (y * 32 + x) * 4;
            pix[at..at + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    };
    let countmode = key.mode == "count";
    let centers = if countmode {
        [(6., 11.), (13., 11.), (6., 20.), (13., 20.)]
    } else {
        [(9., 9.), (23., 9.), (9., 23.), (23., 23.)]
    };
    for (i, (cx, cy)) in centers.into_iter().enumerate() {
        let status = key.dots[i];
        let radius = if countmode { 3.3 } else { 5.5 };
        let color = match status {
            0 => [110, 117, 130],
            1 => [220, 225, 232],
            2 => [112, 236, 187],
            _ => [255, 167, 65],
        };
        for y in 0..32 {
            for x in 0..32 {
                let d = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                if d <= radius && (status >= 2 || d >= radius - 1.6) {
                    put(x, y, color);
                }
            }
        }
    }
    if countmode {
        let count = key.count.min(99).to_string();
        let start = if count.len() == 1 { 22 } else { 19 };
        for (i, c) in count.bytes().enumerate() {
            let digit = DIGITS[(c - b'0') as usize];
            for (y, v) in digit.into_iter().enumerate() {
                for x in 0..3 {
                    if v & (1 << (2 - x)) != 0 {
                        put(start + i * 6 + x, 12 + y, [255, 255, 255]);
                        put(start + i * 6 + x, 13 + y, [255, 255, 255]);
                    }
                }
            }
        }
    }
    let mut bits = std::ptr::null_mut();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 32,
            biHeight: -32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let color = CreateDIBSection(
        HDC::default(),
        &info,
        DIB_RGB_COLORS,
        &mut bits,
        HANDLE::default(),
        0,
    )
    .ok()?;
    if bits.is_null() {
        let _ = DeleteObject(color);
        return None;
    }
    std::ptr::copy_nonoverlapping(pix.as_ptr(), bits.cast::<u8>(), pix.len());
    let maskbits = [0u8; 128];
    let mask = CreateBitmap(32, 32, 1, 1, Some(maskbits.as_ptr().cast()));
    if mask.is_invalid() {
        let _ = DeleteObject(color);
        return None;
    }
    let ii = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&ii).ok();
    let _ = DeleteObject(mask);
    let _ = DeleteObject(color);
    icon
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icons_create_for_all_states_and_count() {
        unsafe {
            for mode in ["grid", "count"] {
                let icon = render(&IconKey {
                    mode: mode.into(),
                    dots: [0, 1, 2, 3],
                    count: 23,
                })
                .expect("native tray icon");
                assert!(!icon.is_invalid());
                windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon).expect("release icon");
            }
        }
    }
}
