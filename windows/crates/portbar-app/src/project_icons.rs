//! Bounded native WIC project icon decoder, no image-processing runtime.
use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::{
            Direct2D::{ID2D1Bitmap, ID2D1RenderTarget},
            Imaging::*,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
    },
};
pub fn discover(path: &Path) -> Option<PathBuf> {
    for name in [
        "apple-touch-icon.png",
        "icon.png",
        "favicon.ico",
        "favicon.png",
        "public/apple-touch-icon.png",
        "public/icon.png",
        "public/favicon.ico",
        "public/favicon.png",
        "app/icon.png",
        "app/favicon.ico",
        "src/app/icon.png",
        "src/app/favicon.ico",
    ] {
        let file = path.join(name);
        if std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024) {
            return Some(file);
        }
    }
    let app = path.join("app.json");
    if std::fs::metadata(&app).is_ok_and(|m| m.len() < 128 * 1024) {
        let doc = serde_json::from_slice::<serde_json::Value>(&std::fs::read(app).ok()?).ok()?;
        let p = doc
            .pointer("/expo/icon")
            .or_else(|| doc.get("icon"))?
            .as_str()?;
        let file = path.join(p).canonicalize().ok()?;
        let root = path.canonicalize().ok()?;
        if file.starts_with(root) && file.is_file() {
            return Some(file);
        }
    }
    None
}
pub unsafe fn bitmap(target: &ID2D1RenderTarget, path: &Path) -> Option<ID2D1Bitmap> {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024) {
        return None;
    }
    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
        return None;
    }
    let result = (|| {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return None;
        }
        let max = w.max(h);
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                (w * 32 / max).max(1),
                (h * 32 / max).max(1),
                WICBitmapInterpolationModeFant,
            )
            .ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        target.CreateBitmapFromWicBitmap(&conv, None).ok()
    })();
    CoUninitialize();
    result
}
