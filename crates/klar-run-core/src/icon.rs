//! OS-native application & file icon extraction (RGBA bitmaps).
//!
//! On Windows, uses `SHGetFileInfoW` (`SHGFI_ICON | SHGFI_LARGEICON`) with `GetIconInfo`
//! and `GetDIBits` so `.lnk` Start Menu shortcuts, `.exe` apps, `.url` links, folders,
//! and associated file types all get their exact native Windows icons.

use std::path::Path;

#[derive(Debug, Clone)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Extract the OS-native icon for `path` as an RGBA bitmap, or `None` if unavailable.
pub fn extract_os_icon(path: &Path) -> Option<IconBitmap> {
    #[cfg(target_os = "windows")]
    {
        extract_windows_icon(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        None
    }
}

/// Convert top-down 32-bit BGRA pixels from `GetDIBits` into RGBA, falling back to
/// the monochrome `mask_bgra` bitmap when legacy 24-bit icons have all-zero alpha.
pub fn bgra_to_rgba_with_mask_fallback(bgra: &[u8], mask_bgra: Option<&[u8]>) -> Vec<u8> {
    let mut rgba = vec![0u8; bgra.len()];
    let mut has_nonzero_alpha = false;
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2]; // R
        dst[1] = src[1]; // G
        dst[2] = src[0]; // B
        dst[3] = src[3]; // A
        if src[3] != 0 {
            has_nonzero_alpha = true;
        }
    }
    if !has_nonzero_alpha {
        if let Some(mask) = mask_bgra
            && mask.len() == rgba.len()
        {
            for (m, dst) in mask
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
                // In Win32 icon masks, black (0) = opaque, white (255) = transparent
                dst[3] = if m[0] == 0 { 255 } else { 0 };
            }
        } else {
            for dst in rgba.as_chunks_mut::<4>().0 {
                dst[3] = 255;
            }
        }
    }
    rgba
}

#[cfg(target_os = "windows")]
fn extract_windows_icon(path: &Path) -> Option<IconBitmap> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC,
    };
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, WIN32_FIND_DATAW};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::UI::Shell::{
        ExtractIconExW, IShellItemImageFactory, IShellLinkW, SHCreateItemFromParsingName,
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW, SIIGBF_ICONONLY, ShellLink,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    use windows::core::{ComInterface, PCWSTR};

    fn read_dib_bgra(hdc: HDC, hbm: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        // SAFETY: `buf` is sized for `w * h * 4` bytes matching `bmi`.
        let lines = unsafe {
            GetDIBits(
                hdc,
                hbm,
                0,
                h as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 { None } else { Some(buf) }
    }

    unsafe fn sh_get_icon(wide_path: &[u16]) -> Option<HICON> {
        let mut shfi = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide_path.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok == 0 || shfi.hIcon.is_invalid() {
            None
        } else {
            Some(shfi.hIcon)
        }
    }

    /// Resolve a `.lnk` shortcut's own icon location or target executable so Windows
    /// does not composite the shortcut arrow overlay onto the icon.
    unsafe fn resolve_lnk_icon(wide_lnk: &[u16]) -> Option<HICON> {
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let persist: IPersistFile = link.cast().ok()?;
            persist.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ).ok()?;

            // 1. Explicit IconLocation (custom .ico or .dll/.exe with index, expanding %ENV%)
            let mut icon_buf = [0u16; 1024];
            let mut icon_idx: i32 = 0;
            if link.GetIconLocation(&mut icon_buf, &mut icon_idx).is_ok() && icon_buf[0] != 0 {
                icon_buf[1023] = 0;
                let mut expanded = [0u16; 1024];
                let exp_len =
                    ExpandEnvironmentStringsW(PCWSTR(icon_buf.as_ptr()), Some(&mut expanded));
                let icon_ptr = if exp_len > 0 && (exp_len as usize) <= expanded.len() {
                    expanded[1023] = 0;
                    &expanded[..]
                } else {
                    &icon_buf[..]
                };
                let mut large = HICON::default();
                let count = ExtractIconExW(
                    PCWSTR(icon_ptr.as_ptr()),
                    icon_idx,
                    Some(&mut large),
                    None,
                    1,
                );
                if count > 0 && !large.is_invalid() {
                    return Some(large);
                }
                if let Some(h) = sh_get_icon(icon_ptr) {
                    return Some(h);
                }
            }

            // 2. Target path (e.g. .exe) — querying the target avoids the .lnk overlay
            let mut target_buf = [0u16; 1024];
            let mut find_data = WIN32_FIND_DATAW::default();
            if link.GetPath(&mut target_buf, &mut find_data, 0).is_ok() && target_buf[0] != 0 {
                target_buf[1023] = 0;
                if let Some(h) = sh_get_icon(&target_buf) {
                    return Some(h);
                }
            }
            None
        }
    }

    unsafe fn hbitmap_to_icon(hbm_color: HBITMAP, hbm_mask: Option<HBITMAP>) -> Option<IconBitmap> {
        unsafe {
            if hbm_color.is_invalid() {
                return None;
            }
            let mut bm = BITMAP::default();
            let sz = GetObjectW(
                hbm_color,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bm as *mut BITMAP).cast::<c_void>()),
            );
            if sz == 0
                || bm.bmWidth <= 0
                || bm.bmHeight <= 0
                || bm.bmWidth > 256
                || bm.bmHeight > 256
            {
                return None;
            }
            let hdc = CreateCompatibleDC(HDC::default());
            if hdc.is_invalid() {
                return None;
            }
            let bgra = read_dib_bgra(hdc, hbm_color, bm.bmWidth, bm.bmHeight);
            let mask = hbm_mask
                .filter(|m| !m.is_invalid())
                .and_then(|m| read_dib_bgra(hdc, m, bm.bmWidth, bm.bmHeight));
            let _ = DeleteDC(hdc);

            let bgra = bgra?;
            let rgba = bgra_to_rgba_with_mask_fallback(&bgra, mask.as_deref());
            Some(IconBitmap {
                width: bm.bmWidth as u32,
                height: bm.bmHeight as u32,
                rgba,
            })
        }
    }

    /// Extract a 48x48 icon for `shell:AppsFolder\<AUMID>` Store/UWP apps via `IShellItemImageFactory`.
    unsafe fn extract_shell_item_icon(wide_parsing_name: &[u16]) -> Option<IconBitmap> {
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide_parsing_name.as_ptr()), None).ok()?;
            let hbm = factory
                .GetImage(SIZE { cx: 48, cy: 48 }, SIIGBF_ICONONLY)
                .ok()?;
            let res = hbitmap_to_icon(hbm, None);
            let _ = DeleteObject(hbm);
            res
        }
    }

    let path_str = path.to_string_lossy();
    let is_shell_uri = path_str.starts_with("shell:");
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let is_lnk = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));

    // SAFETY: Standard Win32 shell/GDI icon extraction with deterministic cleanup.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();

        let result = (|| -> Option<IconBitmap> {
            if is_shell_uri {
                return extract_shell_item_icon(&wide);
            }
            let hicon = if is_lnk {
                resolve_lnk_icon(&wide).or_else(|| sh_get_icon(&wide))
            } else {
                sh_get_icon(&wide)
            }?;

            let mut info = ICONINFO::default();
            let got_info = GetIconInfo(hicon, &mut info).is_ok();
            let _ = DestroyIcon(hicon);
            if !got_info {
                return None;
            }

            let bitmap_res = hbitmap_to_icon(info.hbmColor, Some(info.hbmMask));

            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor);
            }
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask);
            }
            bitmap_res
        })();

        if need_uninit {
            CoUninitialize();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_swizzles_rgba_and_applies_mask_when_alpha_is_zero() {
        // 32-bit icon with non-zero alpha preserves alpha
        let bgra = [10, 20, 30, 200, 40, 50, 60, 0];
        let rgba = bgra_to_rgba_with_mask_fallback(&bgra, None);
        assert_eq!(rgba, vec![30, 20, 10, 200, 60, 50, 40, 0]);

        // Legacy 24-bit icon (all alpha = 0) uses mask (0 = opaque, 255 = transparent)
        let legacy = [10, 20, 30, 0, 40, 50, 60, 0];
        let mask = [0, 0, 0, 0, 255, 255, 255, 0];
        let rgba2 = bgra_to_rgba_with_mask_fallback(&legacy, Some(&mask));
        assert_eq!(rgba2, vec![30, 20, 10, 255, 60, 50, 40, 0]);
    }
}
