//! 맥의 한/영 상태를 읽고 폰 키보드 앱의 언어를 거기에 맞춘다.

use std::{ffi::c_void, ptr::NonNull, time::Duration};

use objc2_core_foundation::{CFRetained, CFString, CFType};

use crate::adb::Adb;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyInputSourceID: &'static CFString;
    fn TISCopyCurrentKeyboardInputSource() -> *mut CFType;
    fn TISGetInputSourceProperty(source: *const CFType, key: &CFString) -> *const c_void;
}

/// 맥 입력기가 한글이면 참. 메인 스레드에서만 부른다.
pub fn mac_is_korean() -> bool {
    // SAFETY: Copy 규칙으로 받은 입력 소스를 소유하고, 속성은 그 소스가 살아 있는 동안만 읽는다.
    unsafe {
        let Some(source) = NonNull::new(TISCopyCurrentKeyboardInputSource()) else { return false };
        let source = CFRetained::from_raw(source);
        let id = TISGetInputSourceProperty(&*source, kTISPropertyInputSourceID).cast::<CFString>();
        id.as_ref().is_some_and(|id| id.to_string().contains("Korean"))
    }
}

/// 폰 키보드 앱의 상태.
#[derive(Clone, Debug, PartialEq)]
pub struct Ime {
    pub korean: bool,
    /// 언어를 구분하는 값. 전환 키가 먹혔는지 볼 때 쓴다.
    pub subtype: String,
    /// 키보드 앱은 한 번에 한 화면에만 붙는다. 다른 화면에서는 한글이 조합되지 않는다.
    pub display: i32,
}

/// 알 수 없으면 `None`.
pub fn phone_ime(adb: &Adb, serial: &str) -> Option<Ime> {
    let script = "i=$(settings get secure selected_input_method_subtype); d=$(dumpsys input_method); \
                  echo \"$d\" | grep -m1 -oE 'mCurTokenDisplayId=-?[0-9]+'; \
                  echo \"$d\" | grep -m1 -oE \"mSubtypeId=$i mSubtypeLocale=[^ ]+\"";
    parse_ime(&adb.on(serial, &["shell", script], Duration::from_secs(3)).ok()?)
}

fn parse_ime(out: &str) -> Option<Ime> {
    let field = |name: &str| out.split_whitespace().find_map(|w| w.strip_prefix(name)).filter(|v| !v.is_empty());
    let locale = field("mSubtypeLocale=")?;
    Some(Ime {
        korean: locale == "ko" || locale.starts_with("ko_") || locale.starts_with("ko-"),
        subtype: field("mSubtypeId=")?.into(),
        display: field("mCurTokenDisplayId=")?.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ime() {
        let ime = parse_ime("mCurTokenDisplayId=22\nmSubtypeId=4521984 mSubtypeLocale=ko\n").unwrap();
        assert_eq!(ime, Ime { korean: true, subtype: "4521984".into(), display: 22 });
        assert!(!parse_ime("mCurTokenDisplayId=0\nmSubtypeId=65537 mSubtypeLocale=en_US").unwrap().korean);
        assert!(!parse_ime("mCurTokenDisplayId=0\nmSubtypeId=1 mSubtypeLocale=kok").unwrap().korean);
        assert_eq!(parse_ime("mCurTokenDisplayId=0\n"), None);
    }
}
