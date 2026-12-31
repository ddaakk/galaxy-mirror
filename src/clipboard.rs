//! 맥 클립보드에 새로 복사한 글이 있는지 본다.

use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};

/// 암호 관리자 등이 다른 곳에 남기지 말라고 붙이는 표시 (nspasteboard.org).
const PRIVATE: [&str; 2] = ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"];

#[derive(Clone, Copy, Default)]
pub struct Watcher {
    /// 마지막으로 본 변경 번호.
    seen: Option<isize>,
}

impl Watcher {
    /// 지난번에 본 뒤로 새로 복사한 글. 처음에는 지금 들어 있는 글을 돌려준다.
    pub fn changed(&mut self) -> Option<String> {
        self.check(&NSPasteboard::generalPasteboard())
    }

    fn check(&mut self, board: &NSPasteboard) -> Option<String> {
        let count = board.changeCount();
        if self.seen == Some(count) {
            return None;
        }
        // 비우고 쓰는 사이에 보았으면 다음에 다시 본다.
        let types = board.types().filter(|t| !t.is_empty())?;
        self.seen = Some(count);
        if types.iter().any(|t| PRIVATE.contains(&t.to_string().as_str())) {
            return None;
        }
        // SAFETY: AppKit이 제공하는 상수다.
        let text = board.stringForType(unsafe { NSPasteboardTypeString })?.to_string();
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSString;

    #[test]
    fn reports_each_copy_once_and_skips_secrets() {
        // 사용자의 클립보드를 건드리지 않는 별도 보드.
        let board = NSPasteboard::pasteboardWithUniqueName();
        let copy = |text: &str, private: bool| {
            board.clearContents();
            board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
            if private {
                board.setString_forType(&NSString::from_str(""), &NSString::from_str(PRIVATE[0]));
            }
        };
        let mut w = Watcher::default();
        copy("안녕", false);
        assert_eq!(w.check(&board).as_deref(), Some("안녕"));
        assert_eq!(w.check(&board), None);
        copy("안녕", false);
        assert_eq!(w.check(&board).as_deref(), Some("안녕"), "같은 글도 다시 복사하면 알린다");
        copy("암호", true);
        assert_eq!(w.check(&board), None);
        board.clearContents();
        assert_eq!(w.check(&board), None);
        board.setString_forType(&NSString::from_str("늦게 쓴 글"), unsafe { NSPasteboardTypeString });
        assert_eq!(w.check(&board).as_deref(), Some("늦게 쓴 글"));
    }
}
