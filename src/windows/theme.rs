use windows::{
    core::w,
    Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
};

/// Queries the Windows app theme registry to determine if the system area is using a light theme.
///
/// If the registry value is missing or the query fails, it recovers to the safe default behavior of
/// a dark theme (`false`). This function does not read any authentication or configuration files,
/// and performs only a single read-only registry lookup on the calling thread.
pub(crate) fn system_uses_light_theme() -> bool {
    let value = unsafe {
        let mut value = 0_u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
        .is_ok()
        .then_some(value)
    };
    light_theme_from_registry_value(value)
}

fn light_theme_from_registry_value(value: Option<u32>) -> bool {
    value.is_some_and(|value| value != 0)
}

/// Returns the Windows DWM accent in GDI COLORREF order, or None to keep the theme fallback.
pub(crate) fn system_accent_color() -> Option<u32> {
    let mut color = 0_u32;
    let mut opaque = windows::core::BOOL::default();
    // SAFETY: Both output pointers refer to valid local variables for this call.
    unsafe { windows::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut color, &mut opaque) }
        .ok()
        .map(|()| colorref_from_argb(color))
}

fn colorref_from_argb(argb: u32) -> u32 {
    ((argb & 0xff) << 16) | (argb & 0x0000_ff00) | ((argb >> 16) & 0xff)
}

#[cfg(test)]
mod tests {
    use super::light_theme_from_registry_value;

    #[test]
    fn missing_theme_registry_value_falls_back_to_dark() {
        assert!(!light_theme_from_registry_value(None));
        assert!(!light_theme_from_registry_value(Some(0)));
        assert!(light_theme_from_registry_value(Some(1)));
    }

    #[test]
    fn windows_accent_discards_alpha_and_converts_argb_to_colorref() {
        assert_eq!(super::colorref_from_argb(0xcc00_78d4), 0x00d4_7800);
        assert_eq!(super::colorref_from_argb(0xff12_3456), 0x0056_3412);
    }
}
