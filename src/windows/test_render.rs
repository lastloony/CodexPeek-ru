//! A helper test that performs actual GDI drawing from a memory bitmap.

use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HDC, HGDIOBJ,
};

/// Draws test data to a memory DC and optionally saves the BMP.
///
/// `paint` borrows a valid DC for the duration of the call. Write `name.bmp` to the directory only
/// when `CODEX_PEEK_RENDER_DIR` is set. Tests must pass only fixed data with no real user
/// information.
pub(crate) fn surface(name: &str, width: i32, height: i32, paint: impl FnOnce(HDC)) {
    assert!(width > 0 && height > 0);
    // SAFETY: This function owns the DC and bitmap. It deselects and releases them after painting.
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        assert!(!dc.is_invalid());
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            paint(dc);
            if let Some(directory) = std::env::var_os("CODEX_PEEK_RENDER_DIR") {
                let pixels =
                    std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
                let mut bmp = Vec::with_capacity(54 + pixels.len());
                bmp.extend_from_slice(b"BM");
                bmp.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
                bmp.extend_from_slice(&[0; 4]);
                bmp.extend_from_slice(&54_u32.to_le_bytes());
                bmp.extend_from_slice(&40_u32.to_le_bytes());
                bmp.extend_from_slice(&width.to_le_bytes());
                bmp.extend_from_slice(&(-height).to_le_bytes());
                bmp.extend_from_slice(&1_u16.to_le_bytes());
                bmp.extend_from_slice(&32_u16.to_le_bytes());
                bmp.extend_from_slice(&[0; 24]);
                bmp.extend_from_slice(pixels);
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).unwrap();
                std::fs::write(directory.join(format!("{name}.bmp")), bmp).unwrap();
            }
        }));
        SelectObject(dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        let _ = ReleaseDC(None, screen);
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }
}
