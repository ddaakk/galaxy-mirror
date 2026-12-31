//! 미러링 세션 하나: 서버 실행, 소켓 연결, 영상·제어 스레드.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
    path::Path,
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui::ColorImage;

use crate::{
    adb::Adb,
    decoder::Decoder,
    input::language_key,
    language::{Ime, phone_ime},
    protocol::{self, Control, VideoPacket},
};

const SERVER: &[u8] = include_bytes!("../assets/scrcpy-server-v5.2");
/// 앱 창의 가상 화면. 휴대폰 비율이라 대부분의 앱이 자연스럽게 보인다.
const APP_DISPLAY: &str = "1080x2160/420";
/// 붙여넣기 뒤 앱이 클립보드를 읽기 전에 다음 입력이 덮어쓰지 않도록 두는 간격.
/// 폰은 읽은 시점을 알려주지 않는다. 그동안 쌓인 붙여넣기는 하나로 합친다.
const PASTE_GAP: Duration = Duration::from_millis(200);
/// 폰 키보드 앱이 언어를 바꾸고 상태에 반영하는 시간.
const LANGUAGE_GAP: Duration = Duration::from_millis(150);
const LANGUAGE_RETRY: Duration = Duration::from_secs(1);
/// 폰에 보낸 글이 클립보드 동기화로 되돌아올 수 있는 시간.
const ECHO_WINDOW: Duration = Duration::from_secs(3);

/// 폰 클립보드에 대해 아는 것.
#[derive(Default)]
struct Clipboard {
    /// 최근에 폰으로 보낸 글.
    sent: Vec<(Instant, String)>,
    /// 지금 폰에 들어 있는 글. 같은 글을 되돌려 보내지 않는다.
    phone: Option<String>,
}

impl Clipboard {
    fn sending(&mut self, text: &str) {
        self.sent.retain(|(at, _)| at.elapsed() < ECHO_WINDOW);
        self.sent.push((Instant::now(), text.into()));
        self.phone = Some(text.into());
    }

    /// 폰에서 온 글이 새로 복사한 것이면 참.
    fn received(&mut self, text: &str) -> bool {
        let echo = self.sent.iter().any(|(at, t)| at.elapsed() < ECHO_WINDOW && protocol::clip(t) == text);
        if !echo {
            self.phone = Some(text.into());
        }
        !echo
    }
}

type SharedClipboard = Arc<Mutex<Clipboard>>;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_size: u32,
    pub bit_rate: u32,
    pub clipboard_sync: bool,
}

/// 제어 스레드가 순서대로 처리하는 일.
enum Outgoing {
    Message(Control),
    /// 폰 언어를 맞춘다. 끝날 때까지 뒤의 입력은 기다린다.
    Language {
        korean: bool,
    },
}

impl Outgoing {
    fn pastes(&self, expected: &str) -> bool {
        matches!(self, Self::Message(Control::SetClipboard { text, paste: true }) if text == expected)
    }
}

pub struct Session {
    pub serial: String,
    pub name: String,
    pub clipboard_sync: bool,
    pub frames: AtomicU64,
    /// 아직 화면에 그리지 않은 최신 프레임. 밀린 프레임은 버린다.
    latest: Mutex<Option<ColorImage>>,
    alive: AtomicBool,
    control: Sender<Outgoing>,
    video: TcpStream,
    control_socket: TcpStream,
    server: Mutex<Child>,
}

impl Session {
    pub fn start(
        adb: &Adb,
        serial: &str,
        opts: Options,
        app: Option<&str>,
        work_dir: &Path,
        on_frame: impl Fn() + Send + 'static,
    ) -> Result<Arc<Self>> {
        let (scid, jar) = push_server(adb, serial, work_dir)?;
        let socket = format!("localabstract:scrcpy_{scid:08x}");
        // 무선 연결에서 reverse가 막히는 기기가 있어 forward만 쓴다.
        let port = adb.on(serial, &["forward", "tcp:0", &socket], Duration::from_secs(5))?;
        let port: u16 = port.trim().parse().context("adb forward 포트 해석 실패")?;

        let started = launch(adb, serial, opts, app.is_some(), scid, &jar, port);
        // 이미 맺은 연결은 forward를 지워도 유지된다.
        let _ = adb.on(serial, &["forward", "--remove", &format!("tcp:{port}")], Duration::from_secs(5));
        if started.is_err() {
            remove(adb, serial, &jar);
        }
        let (server, video, control_socket, name, display) = started?;

        let (tx, rx) = mpsc::channel();
        let session = Arc::new(Self {
            serial: serial.into(),
            name,
            clipboard_sync: opts.clipboard_sync,
            frames: AtomicU64::new(0),
            latest: Mutex::new(None),
            alive: AtomicBool::new(true),
            control: tx,
            video,
            control_socket,
            server: Mutex::new(server),
        });
        let video = session.video.try_clone()?;
        let writer = session.control_socket.try_clone()?;
        let reader = session.control_socket.try_clone()?;
        let s = session.clone();
        thread::spawn(move || {
            if let Err(e) = s.video_loop(video, &on_frame) {
                eprintln!("영상 스트림 종료: {e:#}");
            }
            s.stop();
            on_frame();
        });
        let clipboard = SharedClipboard::default();
        let shared = clipboard.clone();
        let (keyboard_adb, keyboard_serial) = (adb.clone(), serial.to_owned());
        thread::spawn(move || {
            control_writer(writer, rx, &shared, || {
                phone_ime(&keyboard_adb, &keyboard_serial).filter(|ime| ime.display == display.load(Ordering::Relaxed))
            })
        });
        thread::spawn(move || clipboard_reader(reader, &clipboard));
        session.send(Control::KeyboardCreate);
        if let Some(package) = app {
            session.send(Control::StartApp(package.into()));
        }
        Ok(session)
    }

    fn video_loop(&self, socket: TcpStream, on_frame: &impl Fn()) -> Result<()> {
        let mut r = BufReader::with_capacity(256 * 1024, socket);
        let codec = protocol::read_u32(&mut r)?;
        ensure!(codec == protocol::CODEC_H264, "폰이 H.264 영상을 시작하지 못했습니다 (codec {codec:#x})");
        let mut decoder = None;
        loop {
            match protocol::read_video_packet(&mut r)? {
                VideoPacket::Size { width, height } => eprintln!("영상 크기 {width}x{height}"),
                VideoPacket::Config(c) => decoder = Some(Decoder::new(&c)?),
                VideoPacket::Frame(f) => {
                    let Some(d) = decoder.as_mut() else { continue };
                    match d.decode(&f) {
                        Ok(Some(image)) => {
                            *self.latest.lock().unwrap() = Some(image);
                            self.frames.fetch_add(1, Ordering::Relaxed);
                            on_frame();
                        }
                        Ok(None) => {}
                        // 절전 복귀 등으로 디코더가 무효화되면 세션을 다시 연다.
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }

    pub fn take_frame(&self) -> Option<ColorImage> {
        self.latest.lock().unwrap().take()
    }

    pub fn send(&self, msg: Control) {
        let _ = self.control.send(Outgoing::Message(msg));
    }

    /// 뒤이어 보내는 글자는 언어가 바뀐 다음에 입력된다.
    pub fn set_language(&self, korean: bool) {
        let _ = self.control.send(Outgoing::Language { korean });
    }

    pub fn press(&self, code: u32) {
        for down in [true, false] {
            self.send(Control::Key { down, code, repeat: 0, meta: 0 });
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        if self.alive.swap(false, Ordering::AcqRel) {
            let _ = self.video.shutdown(Shutdown::Both);
            let _ = self.control_socket.shutdown(Shutdown::Both);
            let mut server = self.server.lock().unwrap();
            let _ = server.kill();
            let _ = server.wait();
        }
    }
}

/// 서버는 끝날 때 자기 파일을 지우므로 세션마다 다른 이름으로 올린다.
fn push_server(adb: &Adb, serial: &str, work_dir: &Path) -> Result<(u32, String)> {
    let scid = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u32 & 0x7fff_ffff;
    // 앱 창들은 서로 다른 프로세스라 같은 파일을 동시에 쓰면 안 된다.
    let file = work_dir.join(format!("scrcpy-server-{scid:08x}.jar"));
    let local = file.to_str().context("작업 폴더 경로가 UTF-8이 아닙니다")?;
    std::fs::write(&file, SERVER)?;
    let remote = format!("/data/local/tmp/galaxy-mirror-{scid:08x}.jar");
    let pushed = adb.on(serial, &["push", local, &remote], Duration::from_secs(20));
    let _ = std::fs::remove_file(&file);
    pushed?;
    Ok((scid, remote))
}

fn remove(adb: &Adb, serial: &str, remote: &str) {
    let _ = adb.on(serial, &["shell", "rm", "-f", remote], Duration::from_secs(5));
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppInfo {
    pub name: String,
    pub package: String,
    pub system: bool,
}

/// 폰에서 실행할 수 있는 앱. 직접 설치한 앱이 먼저, 그다음 이름순.
pub fn list_apps(adb: &Adb, serial: &str, work_dir: &Path) -> Result<Vec<AppInfo>> {
    let (_, jar) = push_server(adb, serial, work_dir)?;
    let class_path = format!("CLASSPATH={jar}");
    let version = protocol::SERVER_VERSION;
    let args = ["shell", &class_path, "app_process", "/", "com.genymobile.scrcpy.Server", version, "list_apps=true"];
    let out = adb.on(serial, &args, Duration::from_secs(40));
    remove(adb, serial, &jar);
    let mut apps = parse_apps(&out?);
    ensure!(!apps.is_empty(), "폰에서 앱 목록을 받지 못했습니다");
    apps.sort_by_cached_key(|a| (a.system, a.name.to_lowercase()));
    Ok(apps)
}

/// ` - 이름      패키지` 형식. 이름이 길면 패키지는 다음 줄에 온다.
fn parse_apps(out: &str) -> Vec<AppInfo> {
    let mut apps = Vec::new();
    let mut pending: Option<(String, bool)> = None;
    for line in out.lines() {
        let entry =
            line.strip_prefix(" - ").map(|r| (r, false)).or_else(|| line.strip_prefix(" * ").map(|r| (r, true)));
        if let Some((rest, system)) = entry {
            match rest.rsplit_once("  ") {
                Some((name, package)) if !package.trim().is_empty() => {
                    apps.push(AppInfo { name: name.trim().into(), package: package.trim().into(), system });
                    pending = None;
                }
                _ => pending = Some((rest.trim().into(), system)),
            }
        } else if let Some((name, system)) = pending.take()
            && line.starts_with("   ")
        {
            apps.push(AppInfo { name, package: line.trim().into(), system });
        }
    }
    apps
}

fn launch(
    adb: &Adb,
    serial: &str,
    opts: Options,
    new_display: bool,
    scid: u32,
    jar: &str,
    port: u16,
) -> Result<(Child, TcpStream, TcpStream, String, Arc<AtomicI32>)> {
    let mut args = vec![
        format!("CLASSPATH={jar}"),
        "app_process".into(),
        "/".into(),
        "com.genymobile.scrcpy.Server".into(),
        protocol::SERVER_VERSION.into(),
        format!("scid={scid:08x}"),
        "log_level=info".into(),
        "audio=false".into(),
        "tunnel_forward=true".into(),
        "stay_awake=true".into(),
        // stay_awake는 충전 중에만 듣는다. 배터리로 쓸 때도 폰이 잠들어 연결이 끊기지 않게 한다.
        "keep_active=true".into(),
        format!("max_size={}", opts.max_size),
        format!("video_bit_rate={}", opts.bit_rate),
        "max_fps=60".into(),
        // 앱 창은 본체 없이도 뜨므로 세션마다 동기화한다. 겹쳐 온 글은 clipboard_reader가 거른다.
        format!("clipboard_autosync={}", opts.clipboard_sync),
    ];
    if new_display {
        args.push(format!("new_display={APP_DISPLAY}"));
        args.push("vd_system_decorations=false".into());
        // 화면 키보드와 한글 조합 창을 폰이 아니라 이 창에 띄운다.
        args.push("display_ime_policy=local".into());
    }
    let mut server = adb.spawn_shell(serial, &args)?;
    let log = Arc::new(Mutex::new(String::new()));
    // 폰 본체 화면은 0번. 가상 화면 번호는 서버가 알려 준다.
    let display = Arc::new(AtomicI32::new(if new_display { -1 } else { 0 }));
    let (out, sink, id) = (server.stdout.take().unwrap(), log.clone(), display.clone());
    thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            eprintln!("[폰] {line}");
            if let Some(n) = parse_display_id(&line) {
                id.store(n, Ordering::Relaxed);
            }
            if line.contains("ERROR") {
                *sink.lock().unwrap() = line;
            }
        }
    });
    let result = connect(&mut server, port);
    if result.is_err() {
        let _ = server.kill();
        let _ = server.wait();
    }
    let (video, control, name) = result.map_err(|e| {
        let log = log.lock().unwrap();
        if log.is_empty() { e } else { e.context(log.clone()) }
    })?;
    Ok((server, video, control, name, display))
}

/// `New display: 1080x2160/420 (id=12)`
fn parse_display_id(line: &str) -> Option<i32> {
    line.split_once("New display:")?.1.split_once("(id=")?.1.split_once(')')?.0.parse().ok()
}

fn connect(server: &mut Child, port: u16) -> Result<(TcpStream, TcpStream, String)> {
    // forward 포트는 폰 서버가 준비되기 전에도 연결되므로 더미 바이트로 확인한다.
    let mut video = 'ready: {
        for _ in 0..100 {
            if server.try_wait()?.is_some() {
                bail!("폰의 미러링 서버가 바로 종료되었습니다");
            }
            if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(Duration::from_secs(5)))?;
                if s.read_exact(&mut [0; 1]).is_ok() {
                    break 'ready s;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("폰의 미러링 서버에 연결하지 못했습니다");
    };
    let control = TcpStream::connect(("127.0.0.1", port))?;
    control.set_nodelay(true)?;
    let mut name = [0; 64];
    video.read_exact(&mut name).context("기기 정보를 받지 못했습니다")?;
    video.set_read_timeout(None)?;
    let end = name.iter().position(|&b| b == 0).unwrap_or(64);
    Ok((video, control, String::from_utf8_lossy(&name[..end]).into_owned()))
}

fn control_writer(
    mut socket: TcpStream,
    rx: Receiver<Outgoing>,
    clipboard: &Mutex<Clipboard>,
    ime_here: impl Fn() -> Option<Ime>,
) {
    let mut held = None;
    // 키보드 앱이 이 화면에 없어서 아직 맞추지 못한 언어와 다음 시도 시각.
    let mut wanted: Option<(bool, Instant)> = None;
    while let Some(next) = held.take().or_else(|| rx.recv().ok()) {
        let mut msg = match next {
            Outgoing::Message(msg) => msg,
            Outgoing::Language { korean } => {
                match switch_language(&mut socket, korean, &ime_here) {
                    Ok(true) => wanted = None,
                    Ok(false) => wanted = Some((korean, Instant::now() + LANGUAGE_RETRY)),
                    Err(_) => break,
                }
                continue;
            }
        };
        if let Some((korean, at)) = wanted
            && Instant::now() >= at
            && starts_typing(&msg)
        {
            match switch_language(&mut socket, korean, &ime_here) {
                Ok(true) => wanted = None,
                Ok(false) => wanted = Some((korean, Instant::now() + LANGUAGE_RETRY)),
                Err(_) => break,
            }
        }
        let mut wait = false;
        if let Control::SetClipboard { text, paste } = &mut msg {
            let pasted = *paste;
            if pasted {
                held = merge_pastes(text, &rx);
            }
            let mut clipboard = clipboard.lock().unwrap();
            if !pasted && clipboard.phone.as_deref() == Some(text) {
                continue;
            }
            clipboard.sending(text);
            // 같은 글을 거듭 붙여넣을 때는 클립보드가 바뀌지 않으므로 기다리지 않는다.
            wait = pasted && !held.as_ref().is_some_and(|next| next.pastes(text));
        }
        if socket.write_all(&msg.encode()).is_err() {
            break;
        }
        if wait {
            thread::sleep(PASTE_GAP);
        }
    }
}

/// 아무 키도 안 눌린 상태에서 전환해야 하므로 첫 키 하나만 눌린 리포트를 고른다.
fn starts_typing(msg: &Control) -> bool {
    matches!(msg, Control::KeyboardReport([_, _, first, 0, 0, 0, 0, 0]) if *first != 0)
}

/// 전환 키를 보내고 실제로 바뀌었는지 확인한다. 언어가 셋 이상이어도 돌아가며 찾는다.
/// 키보드 앱이 이 화면에 없으면 전환 키가 공백으로 입력되므로 보내지 않고 거짓을 돌려준다.
fn switch_language(socket: &mut impl Write, korean: bool, ime_here: impl Fn() -> Option<Ime>) -> std::io::Result<bool> {
    let mut before = None;
    for _ in 0..5 {
        let Some(ime) = ime_here() else { return Ok(false) };
        if ime.korean == korean {
            return Ok(true);
        }
        if before.as_ref() == Some(&ime.subtype) {
            return Ok(false); // 전환 키를 받지 않는다. 거듭 보내면 공백만 쌓인다.
        }
        before = Some(ime.subtype);
        for c in language_key() {
            socket.write_all(&c.encode())?;
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(LANGUAGE_GAP);
    }
    Ok(false)
}

/// 이미 대기 중인 붙여넣기를 `text`에 잇고, 처음 만난 다른 일을 돌려준다.
/// 같은 글을 거듭 붙여넣는 것은 잇지 않는다. 이으면 폰과 맥의 클립보드에 두 번 쓴 글이 남는다.
fn merge_pastes(text: &mut String, rx: &Receiver<Outgoing>) -> Option<Outgoing> {
    while let Ok(next) = rx.try_recv() {
        match next {
            Outgoing::Message(Control::SetClipboard { text: more, paste: true }) if more != *text => {
                text.push_str(&more)
            }
            other => return Some(other),
        }
    }
    None
}

/// 동기화를 끄면 서버는 ⌘C로 요청한 텍스트만 보낸다.
fn clipboard_reader(socket: TcpStream, clipboard: &Mutex<Clipboard>) {
    let mut r = BufReader::new(socket);
    let mut mac = arboard::Clipboard::new().ok();
    while let Ok(msg) = protocol::read_device_message(&mut r) {
        if let (Some(text), Some(mac)) = (msg, mac.as_mut())
            && clipboard.lock().unwrap().received(&text)
            // 다른 창이 이미 옮겼거나 맥에서 보낸 글이다. 다시 쓰면 맥에 있던 서식이 사라진다.
            && !mac.get_text().is_ok_and(|t| protocol::clip(&t) == text)
        {
            let _ = mac.set_text(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paste(t: &str) -> Control {
        Control::SetClipboard { text: t.into(), paste: true }
    }

    #[test]
    fn merges_only_adjacent_pastes() {
        let (tx, rx) = mpsc::channel();
        for c in [paste("녕"), paste("하"), Control::Text(" ".into()), paste("세")] {
            tx.send(Outgoing::Message(c)).unwrap();
        }
        let mut text = "안".to_owned();
        let held = merge_pastes(&mut text, &rx);
        assert!(matches!(held, Some(Outgoing::Message(Control::Text(t))) if t == " "));
        assert_eq!(text, "안녕하");
        assert!(matches!(rx.try_recv(), Ok(Outgoing::Message(c)) if c == paste("세")));
    }

    #[test]
    fn language_switch_verifies_and_never_spams() {
        let key: usize = language_key().iter().map(|c| c.encode().len()).sum();
        let ime = |subtype: &str| Some(Ime { korean: subtype == "ko", subtype: subtype.into(), display: 0 });
        let run = |states: &[Option<Ime>]| {
            let left = std::cell::RefCell::new(states.iter().cloned());
            let mut out = Vec::new();
            let done = switch_language(&mut out, true, || left.borrow_mut().next().unwrap()).unwrap();
            (done, out.len() / key)
        };
        assert_eq!(run(&[ime("en"), ime("ja"), ime("ko")]), (true, 2));
        assert_eq!(run(&[ime("ko")]), (true, 0));
        assert_eq!(run(&[ime("en"), ime("en")]), (false, 1)); // 먹지 않으면 멈춘다.
        assert_eq!(run(&[None]), (false, 0)); // 키보드 앱이 다른 화면에 있다.
    }

    #[test]
    fn display_id() {
        assert_eq!(parse_display_id("[server] INFO: New display: 1080x2160/420 (id=12)"), Some(12));
        assert_eq!(parse_display_id("[server] INFO: Device: x (id=3)"), None);
    }

    #[test]
    fn parses_app_list() {
        let out = "[server] INFO: List of apps:\n \
                   * 설정                           com.android.settings\n \
                   - 카카오톡                         com.kakao.talk\n \
                   - A Very Long Application Name Here\n                                   com.long.name\n";
        let app = |n: &str, p: &str, system| AppInfo { name: n.into(), package: p.into(), system };
        assert_eq!(
            parse_apps(out),
            [
                app("설정", "com.android.settings", true),
                app("카카오톡", "com.kakao.talk", false),
                app("A Very Long Application Name Here", "com.long.name", false),
            ]
        );
    }

    #[test]
    fn detects_echo() {
        let mut c = Clipboard::default();
        c.sending("한");
        c.sending("글");
        assert!(!c.received("한"));
        assert_eq!(c.phone.as_deref(), Some("글"), "늦게 온 메아리는 지금 글을 바꾸지 않는다");
        assert!(c.received("폰"));
        assert_eq!(c.phone.as_deref(), Some("폰"));
    }

    #[test]
    fn shares_only_what_the_phone_lacks() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (tx, rx) = mpsc::channel();
        let share = |t: &str| Control::SetClipboard { text: t.into(), paste: false };
        // 폰에서 온 글, 새 글, 같은 글, 거듭 붙여넣기, 처음 글로 되돌아가기.
        for c in [share("폰"), share("가"), share("가"), paste("가"), paste("가"), paste("가"), share("폰")] {
            tx.send(Outgoing::Message(c)).unwrap();
        }
        drop(tx);
        let clipboard = Mutex::new(Clipboard::default());
        clipboard.lock().unwrap().received("폰");
        control_writer(socket, rx, &clipboard, || None);
        let mut out = Vec::new();
        listener.accept().unwrap().0.read_to_end(&mut out).unwrap();
        let expected = [share("가"), paste("가"), paste("가"), paste("가"), share("폰")];
        assert_eq!(out, expected.iter().flat_map(Control::encode).collect::<Vec<_>>());
    }
}
