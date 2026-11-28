use windows::{
    core::w,
    Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
};

/// Windows 앱 테마 레지스트리를 조회해 시스템 영역이 밝은 테마를 사용하는지 반환합니다.
///
/// 레지스트리 값이 없거나 조회에 실패하면 안전한 기존 동작인 어두운 테마(`false`)로
/// 복구합니다. 이 함수는 인증 또는 설정 파일을 읽지 않으며 호출 스레드에서 읽기 전용
/// 레지스트리 조회 한 번만 수행합니다.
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

/// DWM의 현재 Windows 강조색을 GDI COLORREF 순서로 반환하며 실패하면 기본 테마색을 유지합니다.
pub(crate) fn system_accent_color() -> Option<u32> {
    let mut color = 0_u32;
    let mut opaque = windows::core::BOOL::default();
    // SAFETY: 두 출력 포인터는 호출 동안 유효한 지역 변수입니다.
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
