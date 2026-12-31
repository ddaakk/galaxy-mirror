//! egui 입력 이벤트를 폰 제어 메시지로 바꾼다.

use eframe::egui::{
    Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, Rect, TouchPhase, Vec2, vec2,
};

use crate::protocol::{Control, Position, Touch, key, meta};

#[derive(Default)]
pub struct Mapper {
    touching: bool,
    keyboard: Keyboard,
    pointer: Option<Pos2>,
    wheel: Wheel,
}

impl Mapper {
    /// `rect`는 폰 화면이 그려진 영역, `size`는 영상 크기, `hovered`는 그 위에 다른 UI가 없는지.
    pub fn map(&mut self, events: &[Event], rect: Rect, size: [usize; 2], hovered: bool) -> Vec<Control> {
        let mut out = Vec::new();
        let at = |p: Pos2| position(p, rect, size);
        for e in events {
            match e {
                Event::PointerMoved(p) => {
                    self.pointer = Some(*p);
                    if self.touching {
                        out.push(Control::Touch { action: Touch::Move, pos: at(*p) });
                    }
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                    if *pressed && hovered && rect.contains(*pos) {
                        self.touching = true;
                        out.push(Control::Touch { action: Touch::Down, pos: at(*pos) });
                    } else if !*pressed && self.touching {
                        self.touching = false;
                        out.push(Control::Touch { action: Touch::Up, pos: at(*pos) });
                    }
                }
                Event::PointerButton { pos, button, pressed, .. } if hovered && rect.contains(*pos) => {
                    let code = match button {
                        PointerButton::Secondary => key::BACK,
                        PointerButton::Middle => key::HOME,
                        _ => continue,
                    };
                    out.push(Control::Key { down: *pressed, code, repeat: 0, meta: 0 });
                }
                Event::MouseWheel { unit, delta, phase, source, .. } => {
                    let delta = self.wheel.straighten(*delta, *phase, *source);
                    let Some(p) = self.pointer.filter(|p| hovered && rect.contains(*p)) else { continue };
                    let scale = match unit {
                        MouseWheelUnit::Point => 1.0 / 40.0,
                        MouseWheelUnit::Line => 1.0,
                        MouseWheelUnit::Page => 8.0,
                    };
                    // 맥은 내용이 움직이는 쪽, 안드로이드의 가로축은 보려는 쪽이 양수다.
                    let (h, v) = (-delta.x * scale, delta.y * scale);
                    if h != 0.0 || v != 0.0 {
                        out.push(Control::Scroll { pos: at(p), h, v });
                    }
                }
                Event::Copy => out.push(Control::Copy { cut: false }),
                Event::Cut => out.push(Control::Copy { cut: true }),
                Event::Paste(text) => out.push(Control::SetClipboard { text: text.clone(), paste: true }),
                Event::Key { key, physical_key, pressed, repeat, modifiers } => {
                    let shortcut = modifiers.ctrl || modifiers.command;
                    // 맥 입력기가 한글이어도 자판 위치로 보낸다.
                    let k = physical_key.unwrap_or(*key);
                    if let Some(usage) = hid_usage(k).filter(|_| !shortcut || !*pressed)
                        && !*repeat
                    {
                        out.extend(self.keyboard.key(usage, *pressed, *modifiers));
                    }
                    let code = if k == Key::Escape { Some(key::BACK) } else { keycode(k).filter(|_| shortcut) };
                    if let Some(code) = code {
                        out.push(Control::Key {
                            down: *pressed,
                            code,
                            repeat: *repeat as u32,
                            meta: metastate(*modifiers),
                        });
                    }
                }
                Event::ModifiersChanged(m) => {
                    // ⌘를 누른 동안에는 macOS가 키를 뗀 이벤트를 주지 않는다.
                    if m.command || m.ctrl {
                        out.extend(self.keyboard.release());
                    } else {
                        out.extend(self.keyboard.modifiers(*m));
                    }
                }
                Event::WindowFocused(false) => out.extend(self.keyboard.release()),
                _ => {}
            }
        }
        out
    }
}

fn position(p: Pos2, rect: Rect, [w, h]: [usize; 2]) -> Position {
    let f = |v: f32, min: f32, len: f32, max: usize| (((v - min) / len * max as f32) as i32).clamp(0, max as i32 - 1);
    Position {
        x: f(p.x, rect.left(), rect.width(), w),
        y: f(p.y, rect.top(), rect.height(), h),
        size: (w as u16, h as u16),
    }
}

/// 손가락이 이만큼(포인트) 움직이면 스크롤 방향을 정한다.
const AXIS_LOCK: f32 = 6.0;

/// 트랙패드로 세로로 밀어도 가로 움직임이 조금씩 섞여 폰의 탭이나 페이지가 옆으로 넘어간다.
/// 한 번의 스크롤은 처음 정한 한 방향으로만 보낸다.
#[derive(Default)]
struct Wheel {
    horizontal: Option<bool>,
    /// 방향을 정하기 전까지 모아 둔 움직임.
    pending: Vec2,
}

impl Wheel {
    fn straighten(&mut self, delta: Vec2, phase: TouchPhase, source: MouseWheelSource) -> Vec2 {
        let momentum = source == MouseWheelSource::Momentum;
        // 관성은 손가락으로 민 방향을 이어받는다. 휠은 시작과 끝이 없어 한 칸마다 정한다.
        if (phase == TouchPhase::Start && !momentum) || !(momentum || source == MouseWheelSource::Trackpad) {
            *self = Self::default();
        }
        self.pending += delta;
        let wait = source == MouseWheelSource::Trackpad && matches!(phase, TouchPhase::Start | TouchPhase::Move);
        if self.horizontal.is_none() && wait && self.pending.length() < AXIS_LOCK {
            return Vec2::ZERO;
        }
        let d = std::mem::take(&mut self.pending);
        // 비스듬하면 세로로 본다.
        if *self.horizontal.get_or_insert(d.x.abs() > d.y.abs() * 1.5) { vec2(d.x, 0.0) } else { vec2(0.0, d.y) }
    }
}

/// 폰에 연결된 가상 키보드의 눌림 상태.
#[derive(Default)]
struct Keyboard {
    report: [u8; 8],
}

impl Keyboard {
    fn key(&mut self, usage: u8, down: bool, m: Modifiers) -> Option<Control> {
        let mut next = self.report;
        next[0] = hid_modifiers(m);
        let keys = &mut next[2..];
        if !down {
            keys.iter_mut().filter(|k| **k == usage).for_each(|k| *k = 0);
        } else if !keys.contains(&usage)
            && let Some(slot) = keys.iter_mut().find(|k| **k == 0)
        {
            *slot = usage;
        }
        self.set(next)
    }

    fn modifiers(&mut self, m: Modifiers) -> Option<Control> {
        let mut next = self.report;
        next[0] = hid_modifiers(m);
        self.set(next)
    }

    fn release(&mut self) -> Option<Control> {
        self.set([0; 8])
    }

    fn set(&mut self, next: [u8; 8]) -> Option<Control> {
        (next != self.report).then(|| {
            self.report = next;
            Control::KeyboardReport(next)
        })
    }
}

fn hid_modifiers(m: Modifiers) -> u8 {
    (m.shift as u8) << 1 | (m.alt as u8) << 2
}

/// 한/영 전환. 삼성 키보드는 한/영 키(LANG1)를 무시하고 Shift+Space만 받는다.
pub fn language_key() -> [Control; 4] {
    [[2, 0], [2, 0x2C], [2, 0], [0, 0]].map(|[m, k]| Control::KeyboardReport([m, 0, k, 0, 0, 0, 0, 0]))
}

fn hid_usage(k: Key) -> Option<u8> {
    Some(match k {
        Key::Enter => 0x28,
        Key::Backspace => 0x2A,
        Key::Tab => 0x2B,
        Key::Space => 0x2C,
        Key::Minus => 0x2D,
        Key::Equals => 0x2E,
        Key::OpenBracket => 0x2F,
        Key::CloseBracket => 0x30,
        Key::Backslash => 0x31,
        Key::Semicolon => 0x33,
        Key::Quote => 0x34,
        Key::Backtick => 0x35,
        Key::Comma => 0x36,
        Key::Period => 0x37,
        Key::Slash => 0x38,
        Key::Home => 0x4A,
        Key::PageUp => 0x4B,
        Key::Delete => 0x4C,
        Key::End => 0x4D,
        Key::PageDown => 0x4E,
        Key::ArrowRight => 0x4F,
        Key::ArrowLeft => 0x50,
        Key::ArrowDown => 0x51,
        Key::ArrowUp => 0x52,
        _ => match k.name().as_bytes() {
            [c @ b'A'..=b'Z'] => 0x04 + (c - b'A'),
            [b'0'] => 0x27,
            [c @ b'1'..=b'9'] => 0x1E + (c - b'1'),
            _ => return None,
        },
    })
}

fn metastate(m: Modifiers) -> u32 {
    let mut s = 0;
    if m.shift {
        s |= meta::SHIFT;
    }
    if m.alt {
        s |= meta::ALT;
    }
    if m.ctrl || m.command {
        s |= meta::CTRL; // ⌘A, ⌘Z 등은 안드로이드의 Ctrl 단축키로
    }
    s
}

/// ⌘·⌃ 단축키로 보낼 안드로이드 키코드.
fn keycode(k: Key) -> Option<u32> {
    Some(match k {
        Key::Enter => 66,
        Key::Backspace => 67,
        Key::ArrowUp => 19,
        Key::ArrowDown => 20,
        Key::ArrowLeft => 21,
        Key::ArrowRight => 22,
        _ => match k.name().as_bytes() {
            [c @ b'A'..=b'Z'] => 29 + (c - b'A') as u32,
            [c @ b'0'..=b'9'] => 7 + (c - b'0') as u32,
            _ => return None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    const RECT: Rect = Rect { min: pos2(10.0, 20.0), max: pos2(110.0, 220.0) };

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn drag_continues_outside_and_clamps() {
        let mut m = Mapper::default();
        let out = m.map(
            &[
                button(pos2(60.0, 120.0), true),
                Event::PointerMoved(pos2(500.0, -5.0)),
                button(pos2(500.0, -5.0), false),
            ],
            RECT,
            [1000, 2000],
            true,
        );
        let p = |x, y| Position { x, y, size: (1000, 2000) };
        assert_eq!(
            out,
            [
                Control::Touch { action: Touch::Down, pos: p(500, 1000) },
                Control::Touch { action: Touch::Move, pos: p(999, 0) },
                Control::Touch { action: Touch::Up, pos: p(999, 0) },
            ]
        );
    }

    #[test]
    fn ignores_press_outside_or_covered() {
        let mut m = Mapper::default();
        assert!(m.map(&[button(pos2(0.0, 0.0), true), button(pos2(0.0, 0.0), false)], RECT, [10, 10], true).is_empty());
        assert!(m.map(&[button(pos2(60.0, 60.0), true)], RECT, [10, 10], false).is_empty());
    }

    /// 스크롤 이벤트들을 보내고 폰이 받는 (가로, 세로) 값을 포인트 단위로 돌려준다.
    fn scroll(m: &mut Mapper, source: MouseWheelSource, steps: &[(TouchPhase, f32, f32)]) -> Vec<(f32, f32)> {
        let mut events = vec![Event::PointerMoved(pos2(60.0, 120.0))];
        events.extend(steps.iter().map(|&(phase, x, y)| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(x, y),
            phase,
            source,
            modifiers: Modifiers::NONE,
        }));
        let out = m.map(&events, RECT, [1000, 2000], true);
        out.iter()
            .map(|c| match c {
                Control::Scroll { h, v, .. } => ((h * 40.0).round(), (v * 40.0).round()),
                c => panic!("{c:?}"),
            })
            .collect()
    }

    #[test]
    fn vertical_scroll_never_drifts_sideways() {
        use MouseWheelSource::{Momentum, Trackpad};
        use TouchPhase::{End, Move, Start};
        let mut m = Mapper::default();
        // 첫 움직임이 옆으로 튀고 중간에 옆으로 크게 흔들려도 세로로만 간다. 모아 둔 움직임은 잃지 않는다.
        let out =
            scroll(&mut m, Trackpad, &[(Start, -2.0, -1.0), (Move, -3.0, -9.0), (Move, -20.0, -10.0), (End, 0.0, 0.0)]);
        assert_eq!(out, [(0.0, -10.0), (0.0, -10.0)]);
        let out = scroll(&mut m, Momentum, &[(Start, -9.0, -2.0), (Move, -9.0, -1.0), (End, 0.0, 0.0)]);
        assert_eq!(out, [(0.0, -2.0), (0.0, -1.0)]);
    }

    #[test]
    fn horizontal_scroll_follows_the_fingers() {
        use TouchPhase::{Move, Start};
        let mut m = Mapper::default();
        // 손가락을 왼쪽으로 밀면(음수) 오른쪽 내용이 보여야 하고, 안드로이드에서는 양수다.
        let out = scroll(&mut m, MouseWheelSource::Trackpad, &[(Start, -10.0, 1.0), (Move, -10.0, 4.0)]);
        assert_eq!(out, [(10.0, 0.0), (10.0, 0.0)]);
        // 새로 밀면 방향을 다시 정한다.
        let out = scroll(&mut m, MouseWheelSource::Trackpad, &[(Start, 1.0, 10.0)]);
        assert_eq!(out, [(0.0, 10.0)]);
    }

    #[test]
    fn wheel_picks_axis_per_notch() {
        let steps = [(TouchPhase::Move, 0.0, 1.0), (TouchPhase::Move, 1.0, 0.0)];
        let out = scroll(&mut Mapper::default(), MouseWheelSource::Wheel, &steps);
        assert_eq!(out, [(0.0, 1.0), (-1.0, 0.0)]);
    }

    fn press(key: Key, physical: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: Some(physical), pressed, repeat: false, modifiers }
    }

    fn map(m: &mut Mapper, e: &[Event]) -> Vec<Control> {
        m.map(e, RECT, [10, 10], true)
    }

    #[test]
    fn typing_uses_physical_keys_and_never_the_clipboard() {
        let mut m = Mapper::default();
        let none = Modifiers::NONE;
        let out = map(
            &mut m,
            &[
                press(Key::G, Key::G, true, none),
                Event::Text("ㅎ".into()),
                press(Key::K, Key::K, true, none),
                press(Key::G, Key::G, false, none),
                press(Key::K, Key::K, false, none),
            ],
        );
        let r = |a, b| Control::KeyboardReport([0, 0, a, b, 0, 0, 0, 0]);
        assert_eq!(out, [r(0x0A, 0), r(0x0A, 0x0E), r(0, 0x0E), r(0, 0)]);
    }

    #[test]
    fn shift_uses_base_key() {
        let mut m = Mapper::default();
        let out = map(&mut m, &[press(Key::Exclamationmark, Key::Num1, true, Modifiers::SHIFT)]);
        assert_eq!(out, [Control::KeyboardReport([2, 0, 0x1E, 0, 0, 0, 0, 0])]);
    }

    #[test]
    fn shortcuts_and_focus_loss_release_keys() {
        let mut m = Mapper::default();
        map(&mut m, &[press(Key::A, Key::A, true, Modifiers::NONE)]);
        let out = map(&mut m, &[Event::WindowFocused(false)]);
        assert_eq!(out, [Control::KeyboardReport([0; 8])]);
        let out = map(&mut m, &[press(Key::A, Key::A, true, Modifiers::COMMAND)]);
        assert_eq!(out, [Control::Key { down: true, code: 29, repeat: 0, meta: meta::CTRL }]);
        let out = map(&mut m, &[press(Key::Escape, Key::Escape, true, Modifiers::NONE)]);
        assert_eq!(out, [Control::Key { down: true, code: key::BACK, repeat: 0, meta: 0 }]);
    }
}
