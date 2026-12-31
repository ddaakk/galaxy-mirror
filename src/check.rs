//! 창 없이 연결을 점검하는 진단 모드.
//!
//! `galaxy-mirror --check <시리얼> <저장할.png> [app:패키지] [tap:X,Y | swipe:X,Y,X,Y | scroll:X,Y,가로,세로 | text:글 | type:영문 | lang:ko/en | hid:조합키,키 | paste:글 | copy:글 | key:코드 | wait:밀리초]...`
//! 좌표는 0~1 비율이다.

use std::{fs::File, io::BufWriter, path::Path, thread, time::Duration, time::Instant};

use anyhow::{Context, Result, bail};
use eframe::egui::ColorImage;

use crate::{
    adb::Adb,
    config::Config,
    protocol::{Control, Position, Touch},
    session::Session,
};

pub fn run(args: &[String]) -> Result<()> {
    let [serial, png, actions @ ..] = args else {
        bail!("사용법: galaxy-mirror --check <시리얼> <저장할.png> [동작]...");
    };
    let adb = Adb::locate()?;
    adb.start_server()?;
    let app = actions.first().and_then(|a| a.strip_prefix("app:"));
    let actions = if app.is_some() { &actions[1..] } else { actions };
    let begin = Instant::now();
    let s = Session::start(&adb, serial, Config::default().options(), app, &std::env::temp_dir(), || {})?;
    let mut image = loop {
        if let Some(f) = s.take_frame() {
            break f;
        }
        if !s.alive() || begin.elapsed() > Duration::from_secs(20) {
            bail!("첫 화면을 받지 못했습니다");
        }
        thread::sleep(Duration::from_millis(5));
    };
    println!("{}: 첫 화면 {:?}, {}ms", s.name, image.resolution(), begin.elapsed().as_millis());

    for a in actions {
        let (kind, value) = a.split_once(':').context("동작은 종류:값 형식입니다")?;
        let size = image.resolution();
        let nums = || value.split(',').map(|v| Ok(v.parse::<f32>()?)).collect::<Result<Vec<_>>>();
        let touch = |action, x: f32, y: f32| {
            let pos = Position {
                x: (x * size[0] as f32) as i32,
                y: (y * size[1] as f32) as i32,
                size: (size[0] as u16, size[1] as u16),
            };
            s.send(Control::Touch { action, pos });
        };
        match kind {
            "tap" => {
                let [x, y] = nums()?[..] else { bail!("tap:X,Y") };
                touch(Touch::Down, x, y);
                touch(Touch::Up, x, y);
            }
            "swipe" => {
                let [x0, y0, x1, y1] = nums()?[..] else { bail!("swipe:X,Y,X,Y") };
                touch(Touch::Down, x0, y0);
                for i in 1..=20 {
                    let t = i as f32 / 20.0;
                    thread::sleep(Duration::from_millis(10));
                    touch(Touch::Move, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                }
                touch(Touch::Up, x1, y1);
            }
            "scroll" => {
                let [x, y, h, v] = nums()?[..] else { bail!("scroll:X,Y,가로,세로") };
                let pos = Position {
                    x: (x * size[0] as f32) as i32,
                    y: (y * size[1] as f32) as i32,
                    size: (size[0] as u16, size[1] as u16),
                };
                s.send(Control::Scroll { pos, h, v });
            }
            "text" => s.send(Control::Text(value.into())),
            "type" => {
                for c in value.bytes() {
                    let usage = match c {
                        b'a'..=b'z' => 0x04 + (c - b'a'),
                        b' ' => 0x2C,
                        _ => bail!("type은 영문 소문자와 공백만"),
                    };
                    s.send(Control::KeyboardReport([0, 0, usage, 0, 0, 0, 0, 0]));
                    s.send(Control::KeyboardReport([0; 8]));
                    thread::sleep(Duration::from_millis(20));
                }
            }
            // 조합 키와 키를 HID 16진수로: hid:02,2c 는 Shift+Space
            "hid" => {
                let (m, k) = value.split_once(',').context("hid:조합키,키")?;
                let (m, k) = (u8::from_str_radix(m, 16)?, u8::from_str_radix(k, 16)?);
                for r in [[m, 0], [m, k], [m, 0], [0, 0]] {
                    s.send(Control::KeyboardReport([r[0], 0, r[1], 0, 0, 0, 0, 0]));
                    thread::sleep(Duration::from_millis(40));
                }
            }
            "lang" => s.set_language(value == "ko"),
            "paste" => s.send(Control::SetClipboard { text: value.into(), paste: true }),
            "copy" => s.send(Control::SetClipboard { text: value.into(), paste: false }),
            "key" => s.press(value.parse()?),
            "wait" => thread::sleep(Duration::from_millis(value.parse()?)),
            _ => bail!("알 수 없는 동작 {kind}"),
        }
        if let Some(f) = s.take_frame() {
            image = f;
        }
    }
    thread::sleep(Duration::from_millis(500));
    if let Some(f) = s.take_frame() {
        image = f;
    }
    save_png(&image, Path::new(png))?;
    println!("프레임 {}개, 저장: {png}", s.frames.load(std::sync::atomic::Ordering::Relaxed));
    s.stop();
    Ok(())
}

pub fn save_png(image: &ColorImage, path: &Path) -> Result<()> {
    let [w, h] = image.resolution();
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
    enc.write_header()?.write_image_data(&bytes)?;
    Ok(())
}
