//! scrcpy v5.2 와이어 프로토콜 (모든 정수는 빅엔디언).

use std::io::{self, Read};

pub const SERVER_VERSION: &str = "5.2";
pub const CODEC_H264: u32 = 0x6832_3634;
const MAX_PACKET: u32 = 64 * 1024 * 1024;
const MAX_CLIPBOARD: usize = (1 << 18) - 14;
const MAX_TEXT: usize = 300;
const POINTER_FINGER: u64 = -2i64 as u64;

const KEYBOARD_ID: u16 = 1;
/// 표준 HID 키보드. 한/영 키(LANG1, 0x90)까지 쓰도록 키 범위를 0x94로 넓혔다.
#[rustfmt::skip]
const KEYBOARD_DESC: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, // Generic Desktop, Keyboard, Collection
    0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, // 조합 키
    0x75, 0x08, 0x95, 0x01, 0x81, 0x01, // 예약 바이트
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x75, 0x01, 0x95, 0x05, 0x91, 0x02, // LED
    0x75, 0x03, 0x95, 0x01, 0x91, 0x01, // LED 패딩
    0x05, 0x07, 0x19, 0x00, 0x29, 0x94, 0x15, 0x00, 0x26, 0x94, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x00, // 키 6개
    0xC0,
];

pub mod key {
    pub const HOME: u32 = 3;
    pub const BACK: u32 = 4;
    pub const VOLUME_UP: u32 = 24;
    pub const VOLUME_DOWN: u32 = 25;
    pub const POWER: u32 = 26;
    pub const APP_SWITCH: u32 = 187;
    /// 전원 버튼과 달리 이미 켜진 화면을 끄지 않는다.
    pub const WAKEUP: u32 = 224;
}

pub mod meta {
    pub const SHIFT: u32 = 0x1 | 0x40;
    pub const ALT: u32 = 0x2 | 0x10;
    pub const CTRL: u32 = 0x1000 | 0x2000;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    /// 좌표의 기준이 되는 영상 크기. 서버는 현재 크기와 다르면 이벤트를 버린다.
    pub size: (u16, u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down,
    Up,
    Move,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Key {
        down: bool,
        code: u32,
        repeat: u32,
        meta: u32,
    },
    Text(String),
    Touch {
        action: Touch,
        pos: Position,
    },
    Scroll {
        pos: Position,
        h: f32,
        v: f32,
    },
    Copy {
        cut: bool,
    },
    SetClipboard {
        text: String,
        paste: bool,
    },
    DisplayPower(bool),
    Rotate,
    ScanFile(String),
    /// 패키지 이름으로 앱을 이 세션의 화면에 띄운다.
    StartApp(String),
    /// 폰에 가상 물리 키보드를 연결한다. 한글 조합은 폰의 키보드 앱이 한다.
    KeyboardCreate,
    /// HID 부트 키보드 리포트: 조합 키, 예약, 눌린 키 최대 6개.
    KeyboardReport([u8; 8]),
}

/// 폰에 실제로 전해지는 만큼 자른 클립보드 글.
pub fn clip(s: &str) -> &str {
    &s[..s.floor_char_boundary(MAX_CLIPBOARD)]
}

fn put_str(out: &mut Vec<u8>, s: &str, max: usize) {
    let s = &s[..s.floor_char_boundary(max)];
    out.extend((s.len() as u32).to_be_bytes());
    out.extend(s.as_bytes());
}

fn put_pos(out: &mut Vec<u8>, p: &Position) {
    out.extend(p.x.to_be_bytes());
    out.extend(p.y.to_be_bytes());
    out.extend(p.size.0.to_be_bytes());
    out.extend(p.size.1.to_be_bytes());
}

fn scroll_fixed(v: f32) -> i16 {
    ((v / 16.0).clamp(-1.0, 1.0) * 32768.0).min(32767.0) as i16
}

impl Control {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(32);
        match self {
            Control::Key { down, code, repeat, meta } => {
                o.extend([0, !*down as u8]);
                for v in [code, repeat, meta] {
                    o.extend(v.to_be_bytes());
                }
            }
            Control::Text(t) => {
                o.push(1);
                put_str(&mut o, t, MAX_TEXT);
            }
            Control::Touch { action, pos } => {
                let (code, pressure) = match action {
                    Touch::Down => (0, u16::MAX),
                    Touch::Up => (1, 0),
                    Touch::Move => (2, u16::MAX),
                };
                o.extend([2, code]);
                o.extend(POINTER_FINGER.to_be_bytes());
                put_pos(&mut o, pos);
                o.extend(pressure.to_be_bytes());
                o.extend([0; 8]); // action_button, buttons: 손가락 터치에는 없음
            }
            Control::Scroll { pos, h, v } => {
                o.push(3);
                put_pos(&mut o, pos);
                o.extend(scroll_fixed(*h).to_be_bytes());
                o.extend(scroll_fixed(*v).to_be_bytes());
                o.extend([0; 4]);
            }
            Control::Copy { cut } => o.extend([8, 1 + *cut as u8]),
            Control::SetClipboard { text, paste } => {
                o.push(9);
                o.extend([0; 8]); // sequence 0: ACK 불필요
                o.push(*paste as u8);
                put_str(&mut o, text, MAX_CLIPBOARD);
            }
            Control::DisplayPower(on) => o.extend([10, *on as u8]),
            Control::Rotate => o.push(11),
            Control::StartApp(package) => {
                let name = &package[..package.floor_char_boundary(255)];
                o.extend([16, name.len() as u8]);
                o.extend(name.as_bytes());
            }
            Control::KeyboardCreate => {
                o.push(12);
                o.extend(KEYBOARD_ID.to_be_bytes());
                o.extend([0; 5]); // 제조사, 제품, 빈 이름
                o.extend((KEYBOARD_DESC.len() as u16).to_be_bytes());
                o.extend(KEYBOARD_DESC);
            }
            Control::KeyboardReport(r) => {
                o.push(13);
                o.extend(KEYBOARD_ID.to_be_bytes());
                o.extend((r.len() as u16).to_be_bytes());
                o.extend(r);
            }
            Control::ScanFile(p) => {
                o.push(22);
                put_str(&mut o, p, 256);
            }
        }
        o
    }
}

#[derive(Debug, PartialEq)]
pub enum VideoPacket {
    Size { width: u32, height: u32 },
    Config(Vec<u8>),
    Frame(Vec<u8>),
}

pub fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_vec(r: &mut impl Read, len: u32) -> io::Result<Vec<u8>> {
    if len > MAX_PACKET {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("잘못된 패킷 길이 {len}")));
    }
    let mut v = vec![0; len as usize];
    r.read_exact(&mut v)?;
    Ok(v)
}

pub fn read_video_packet(r: &mut impl Read) -> io::Result<VideoPacket> {
    let mut flags = [0; 8];
    r.read_exact(&mut flags)?;
    let last = read_u32(r)?;
    if flags[0] & 0x80 != 0 {
        let width = u32::from_be_bytes(flags[4..].try_into().unwrap());
        return Ok(VideoPacket::Size { width, height: last });
    }
    let data = read_vec(r, last)?;
    Ok(if flags[0] & 0x40 != 0 { VideoPacket::Config(data) } else { VideoPacket::Frame(data) })
}

/// 기기가 보낸 메시지를 읽는다. 클립보드 텍스트면 `Some`, 그 외에는 `None`.
pub fn read_device_message(r: &mut impl Read) -> io::Result<Option<String>> {
    let mut ty = [0; 1];
    r.read_exact(&mut ty)?;
    match ty[0] {
        0 => {
            let len = read_u32(r)?;
            Ok(Some(String::from_utf8_lossy(&read_vec(r, len)?).into_owned()))
        }
        1 => r.read_exact(&mut [0; 8]).map(|()| None),
        2 => {
            let len = read_u32(r)? & 0xffff; // id(u16) + size(u16)
            read_vec(r, len).map(|_| None)
        }
        t => Err(io::Error::new(io::ErrorKind::InvalidData, format!("알 수 없는 메시지 {t}"))),
    }
}

/// Annex B 스트림을 NAL 단위로 나눈다.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).copied().unwrap_or(data.len());
        // NAL은 0x00으로 끝날 수 없으므로 뒤쪽 0은 4바이트 시작 코드나 패딩이다.
        while end > s + 3 && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s + 3 {
            out.push(&data[s + 3..end]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const POS: Position = Position { x: 260, y: 1026, size: (1080, 1920) };

    #[test]
    fn touch_layout() {
        let b = Control::Touch { action: Touch::Down, pos: POS }.encode();
        assert_eq!(b.len(), 32);
        assert_eq!(b[..2], [2, 0]);
        assert_eq!(b[2..10], [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe]);
        assert_eq!(b[10..22], [0, 0, 1, 4, 0, 0, 4, 2, 4, 0x38, 7, 0x80]);
        assert_eq!(b[22..24], [0xff, 0xff]);
    }

    #[test]
    fn key_and_scroll_layout() {
        let k = Control::Key { down: false, code: 66, repeat: 5, meta: 0x41 }.encode();
        assert_eq!(k, [0, 1, 0, 0, 0, 66, 0, 0, 0, 5, 0, 0, 0, 0x41]);
        let s = Control::Scroll { pos: POS, h: 16.0, v: -16.0 }.encode();
        assert_eq!(s.len(), 21);
        assert_eq!(s[13..17], [0x7f, 0xff, 0x80, 0]);
    }

    #[test]
    fn text_truncates_on_char_boundary() {
        let b = Control::Text("가".repeat(101)).encode();
        assert_eq!(b[1..5], 300u32.to_be_bytes());
        let b = Control::Text(format!("a{}", "가".repeat(100))).encode();
        assert_eq!(b[1..5], 298u32.to_be_bytes());
    }

    #[test]
    fn clipboard_layout() {
        let b = Control::SetClipboard { text: "hi".into(), paste: true }.encode();
        assert_eq!(b, [9, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, b'h', b'i']);
    }

    #[test]
    fn start_app_layout() {
        assert_eq!(Control::StartApp("a.b".into()).encode(), [16, 3, b'a', b'.', b'b']);
    }

    #[test]
    fn keyboard_layout() {
        let c = Control::KeyboardCreate.encode();
        assert_eq!(c[..8], [12, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(u16::from_be_bytes([c[8], c[9]]) as usize, c.len() - 10);
        let r = Control::KeyboardReport([2, 0, 4, 0, 0, 0, 0, 0]).encode();
        assert_eq!(r, [13, 0, 1, 0, 8, 2, 0, 4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn video_packets() {
        let mut d = vec![0x80, 0, 0, 0, 0, 0, 4, 0x38, 0, 0, 9, 0x24];
        d.extend([0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 7, 8]);
        d.extend([0x20, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 9]);
        let mut r = &d[..];
        assert_eq!(read_video_packet(&mut r).unwrap(), VideoPacket::Size { width: 1080, height: 2340 });
        assert_eq!(read_video_packet(&mut r).unwrap(), VideoPacket::Config(vec![7, 8]));
        assert_eq!(read_video_packet(&mut r).unwrap(), VideoPacket::Frame(vec![9]));
        assert!(read_video_packet(&mut r).is_err());
    }

    #[test]
    fn rejects_oversized_packet() {
        let d = [0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff];
        assert!(read_video_packet(&mut &d[..]).is_err());
    }

    #[test]
    fn device_messages() {
        let mut d = vec![0, 0, 0, 0, 3];
        d.extend("한".as_bytes());
        d.extend([1, 0, 0, 0, 0, 0, 0, 0, 1]);
        d.extend([2, 0, 1, 0, 2, 5, 5]);
        let mut r = &d[..];
        assert_eq!(read_device_message(&mut r).unwrap(), Some("한".into()));
        assert_eq!(read_device_message(&mut r).unwrap(), None);
        assert_eq!(read_device_message(&mut r).unwrap(), None);
        assert!(r.is_empty());
    }

    #[test]
    fn splits_nals() {
        let d = [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3];
        assert_eq!(nal_units(&d), [&[0x67, 1][..], &[0x68, 2], &[0x65, 3]]);
        assert!(nal_units(&[]).is_empty());
    }
}
