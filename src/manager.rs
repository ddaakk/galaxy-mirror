//! 백그라운드 연결 관리자: 기기 탐색, 페어링, 자동 재연결.

use std::{
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    adb::{Adb, Device, Service, is_same_device, scan_ports},
    config::Config,
    protocol::{Control, key},
    session::{AppInfo, Session, list_apps},
    shortcut,
};

const POLL: Duration = Duration::from_millis(1500);
/// mDNS 서비스가 광고돼도 연결이 거부될 수 있어 재시도 간격을 둔다.
const RETRY: Duration = Duration::from_secs(5);
const SCAN_INTERVAL: Duration = Duration::from_secs(20);

pub enum Command {
    /// `addr`가 없으면 mDNS로 찾은 페어링 화면을 쓴다.
    Pair {
        code: String,
        addr: Option<String>,
    },
    Connect(String),
    /// 특정 기기를 연다. `None`이면 마지막 기기.
    Open(Option<String>),
    Close,
    SetConfig(Config),
    SendFile(PathBuf),
    ListApps,
    /// 앱을 독립된 맥 앱으로 띄운다.
    OpenApp(AppInfo),
}

#[derive(Default)]
pub struct State {
    pub config: Config,
    pub devices: Vec<Device>,
    pub services: Vec<Service>,
    pub session: Option<Arc<Session>>,
    pub apps: Vec<AppInfo>,
    /// 진행 중인 작업 설명.
    pub busy: Option<String>,
    pub notice: Option<Notice>,
    /// 폰이 돌아오면 다시 열어야 하는 상태.
    pub want_open: bool,
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

#[derive(Clone)]
pub struct Manager {
    state: Arc<Mutex<State>>,
    tx: Sender<Command>,
}

impl Manager {
    /// `app`이 있으면 폰 화면 대신 그 앱만 별도 화면에 띄운다.
    pub fn spawn(config: Config, app: Option<String>, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(State { want_open: config.device_id.is_some(), config, ..State::default() }));
        let worker = Worker {
            state: state.clone(),
            repaint: Arc::new(repaint),
            retry_at: Instant::now(),
            scan: None,
            // 본체와 앱 창이 함께 폰을 찾을 때 본체가 먼저 찾게 한다.
            scan_at: Instant::now() + if app.is_some() { POLL * 6 } else { POLL * 2 },
            app,
        };
        thread::spawn(move || worker.run(rx));
        Self { state, tx }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

struct Worker {
    scan: Option<Receiver<Vec<String>>>,
    scan_at: Instant,
    state: Arc<Mutex<State>>,
    app: Option<String>,
    repaint: Repaint,
    retry_at: Instant,
}

impl Worker {
    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap());
        (self.repaint)();
    }

    fn notify(&self, text: String, error: bool) {
        self.update(|s| s.notice = Some(Notice { text, error, at: Instant::now() }));
    }

    fn run(mut self, rx: Receiver<Command>) {
        let adb = loop {
            match Adb::locate().and_then(|a| a.start_server().map(|()| a)) {
                Ok(adb) => break adb,
                Err(e) => self.notify(format!("{e:#}"), true),
            }
            thread::sleep(RETRY);
        };
        loop {
            self.poll(&adb);
            match rx.recv_timeout(POLL) {
                Ok(cmd) => {
                    let result = self.handle(&adb, cmd);
                    self.update(|s| s.busy = None);
                    if let Err(e) = result {
                        self.notify(format!("{e:#}"), true);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn poll(&mut self, adb: &Adb) {
        let devices = adb.devices().unwrap_or_default();
        let services = adb.services().unwrap_or_default();
        let (session, want_open, id) = {
            let s = self.state.lock().unwrap();
            (s.session.clone(), s.want_open, s.config.device_id.clone())
        };
        let mut lost = false;
        if let Some(session) = &session {
            // 화면이 멈춰 있으면 영상 소켓만으로는 Wi-Fi 끊김을 알 수 없다.
            let online = devices.iter().any(|d| d.serial == session.serial && d.ready());
            if !online || !session.alive() {
                session.stop();
                lost = true;
            }
        }
        self.update(|s| {
            if lost {
                s.session = None;
            }
            s.devices = devices.clone();
            s.services = services.clone();
        });

        let idle = session.is_none() || lost;
        let Some(id) = id.filter(|_| want_open && idle && Instant::now() >= self.retry_at) else { return };
        if let Some(d) = devices
            .iter()
            .filter(|d| d.ready())
            .find(|d| is_same_device(&id, &d.serial, &services) || (is_addr(&d.serial) && adb.verify(&id, &d.serial)))
        {
            if let Err(e) = self.open(adb, &d.serial) {
                self.retry_at = Instant::now() + RETRY;
                self.notify(format!("다시 연결하는 중 · {e:#}"), true);
            } else {
                self.remember_addr(&d.serial);
            }
            self.update(|s| s.busy = None);
        } else if let Some(s) = services.iter().find(|s| !s.pairing && s.name == id) {
            // 다음 poll에서 기기 목록에 나타나면 연다.
            if adb.connect(&s.addr).is_err() {
                self.retry_at = Instant::now() + RETRY;
            }
        } else {
            self.find_without_mdns(adb, &id);
        }
    }

    /// mDNS를 막는 공유기에서는 마지막 주소의 포트를 직접 찾는다. 맞는 폰은 다음 poll에서 열린다.
    fn find_without_mdns(&mut self, adb: &Adb, id: &str) {
        if let Some(rx) = &self.scan {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {}
                Ok(addrs) => {
                    for addr in addrs {
                        if adb.connect(&addr).is_ok() && adb.verify(id, &addr) {
                            break;
                        }
                        adb.disconnect(&addr);
                    }
                }
            }
            self.scan = None;
            self.scan_at = Instant::now() + SCAN_INTERVAL;
            return;
        }
        let last = self.state.lock().unwrap().config.last_addr.clone();
        let Some(last) = last.and_then(|a| a.parse::<SocketAddr>().ok()) else { return };
        if Instant::now() < self.scan_at {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.scan = Some(rx);
        thread::spawn(move || {
            // 무선 디버깅을 껐다 켜지 않았다면 포트가 그대로다.
            let same = TcpStream::connect_timeout(&last, Duration::from_secs(1)).is_ok();
            let ports = if same { vec![last.port()] } else { scan_ports(last.ip()) };
            let _ = tx.send(ports.into_iter().map(|p| SocketAddr::new(last.ip(), p).to_string()).collect());
        });
    }

    fn remember_addr(&self, addr: &str) {
        let mut config = self.state.lock().unwrap().config.clone();
        if is_addr(addr) && config.last_addr.as_deref() != Some(addr) {
            config.last_addr = Some(addr.into());
            // 다른 프로세스가 그사이 바꾼 설정을 덮어쓰지 않는다.
            let _ = Config { last_addr: config.last_addr.clone(), ..Config::load() }.save();
            self.update(|s| s.config = config);
        }
    }

    /// mDNS가 안 보여도 이미 저장한 폰이면 GUID를 유지한다.
    fn identify(&self, adb: &Adb, serial: &str) -> String {
        let saved = self.state.lock().unwrap().config.device_id.clone();
        match saved {
            Some(id) if is_addr(serial) && adb.verify(&id, serial) => id,
            _ => device_id(serial, &adb.services().unwrap_or_default()),
        }
    }

    fn handle(&mut self, adb: &Adb, cmd: Command) -> Result<()> {
        match cmd {
            Command::Pair { code, addr } => self.pair(adb, &code, addr)?,
            Command::Connect(addr) => {
                self.busy("연결하는 중…");
                adb.connect(&addr)?;
                let id = self.identify(adb, &addr);
                self.remember_addr(&addr);
                self.close();
                self.open(adb, &addr)?;
                let name = self.state.lock().unwrap().session.as_ref().map(|s| s.name.clone());
                self.remember(id, name)?;
            }
            Command::Open(Some(serial)) => {
                self.close();
                let id = self.identify(adb, &serial);
                self.remember_addr(&serial);
                self.open(adb, &serial)?;
                let name = self.state.lock().unwrap().session.as_ref().map(|s| s.name.clone());
                self.remember(id, name)?;
            }
            Command::Open(None) => {
                if let Some(s) = &self.state.lock().unwrap().session {
                    s.press(key::WAKEUP);
                }
                self.retry_at = Instant::now();
                self.update(|s| s.want_open = s.config.device_id.is_some());
            }
            Command::Close => {
                self.close();
                self.update(|s| s.want_open = false);
            }
            Command::SetConfig(config) => {
                config.save()?;
                let reopen = {
                    let s = self.state.lock().unwrap();
                    let (a, b) = (&s.config, &config);
                    (a.max_size, a.mbps, a.clipboard_sync) != (b.max_size, b.mbps, b.clipboard_sync)
                };
                self.update(|s| s.config = config);
                if reopen {
                    self.close(); // want_open이 유지되므로 새 설정으로 바로 다시 열린다.
                }
            }
            Command::ListApps => {
                let serial = self.active_serial()?;
                self.busy("앱 목록을 불러오는 중…");
                let apps = list_apps(adb, &serial, &Config::dir()?)?;
                self.update(|s| s.apps = apps);
            }
            Command::OpenApp(app) => {
                let serial = self.active_serial()?;
                self.busy(&format!("{} 여는 중…", app.name));
                shortcut::open(adb, &serial, &app).with_context(|| format!("{} 창을 열지 못했습니다", app.name))?;
            }
            Command::SendFile(path) => self.send_file(adb, path)?,
        }
        Ok(())
    }

    fn busy(&self, text: &str) {
        self.update(|s| s.busy = Some(text.into()));
    }

    fn remember(&mut self, id: String, name: Option<String>) -> Result<()> {
        self.retry_at = Instant::now();
        let mut config = self.state.lock().unwrap().config.clone();
        config.device_id = Some(id);
        if name.is_some() {
            config.device_name = name;
        }
        self.update(|s| {
            s.config = config.clone();
            s.want_open = true;
        });
        config.save()
    }

    fn pair(&mut self, adb: &Adb, code: &str, addr: Option<String>) -> Result<()> {
        self.busy("폰의 페어링 화면을 찾는 중…");
        // 근처에 페어링 화면을 연 폰이 여러 대면 코드가 맞는 폰을 찾는다.
        let addrs = match addr {
            Some(a) => vec![a],
            None => wait_for_pairing(adb)?,
        };
        self.busy("페어링하는 중…");
        let mut result = Err(anyhow!("페어링할 폰이 없습니다"));
        for addr in &addrs {
            result = adb.pair(addr, code);
            if result.is_ok() {
                self.remember_addr(addr);
                self.scan_at = Instant::now() + POLL * 2;
                break;
            }
        }
        let guid =
            result.context("페어링하지 못했습니다. 코드가 맞는지, 폰에 코드 화면이 열려 있는지 확인해 주세요")?;
        let guid = guid.context("페어링은 됐지만 기기 ID를 받지 못했습니다. 목록에서 기기를 열어 주세요")?;
        self.close();
        self.remember(guid, None)?;
        self.notify("페어링했습니다. 화면을 여는 중…".into(), false);
        Ok(())
    }

    fn open(&self, adb: &Adb, serial: &str) -> Result<()> {
        self.busy("폰 화면을 여는 중…");
        let options = self.state.lock().unwrap().config.options();
        let repaint = self.repaint.clone();
        let session = Session::start(adb, serial, options, self.app.as_deref(), &Config::dir()?, move || repaint())?;
        self.update(|s| {
            s.session = Some(session);
            s.notice = None;
        });
        Ok(())
    }

    fn active_serial(&self) -> Result<String> {
        let s = self.state.lock().unwrap();
        Ok(s.session.as_ref().context("먼저 폰 화면을 열어 주세요")?.serial.clone())
    }

    fn close(&self) {
        let session = self.state.lock().unwrap().session.take();
        if let Some(s) = session {
            s.stop();
        }
        (self.repaint)();
    }

    /// 큰 파일이 재연결 감시를 막지 않도록 별도 스레드에서 보낸다.
    fn send_file(&self, adb: &Adb, path: PathBuf) -> Result<()> {
        let session = self.state.lock().unwrap().session.clone().context("먼저 폰 화면을 열어 주세요")?;
        let (adb, worker) = (
            adb.clone(),
            Worker {
                state: self.state.clone(),
                app: None,
                repaint: self.repaint.clone(),
                retry_at: self.retry_at,
                scan: None,
                scan_at: self.scan_at,
            },
        );
        let name = path.file_name().context("파일 이름이 없습니다")?.to_string_lossy().into_owned();
        self.notify(format!("{name} 보내는 중…"), false);
        thread::spawn(move || match transfer(&adb, &session, &path, &name) {
            Ok(done) => worker.notify(done, false),
            Err(e) => worker.notify(format!("{name} 전송 실패 · {e:#}"), true),
        });
        Ok(())
    }
}

fn transfer(adb: &Adb, session: &Session, path: &std::path::Path, name: &str) -> Result<String> {
    let local = path.to_str().context("경로가 UTF-8이 아닙니다")?;
    let limit = Duration::from_secs(1800);
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")) {
        adb.on(&session.serial, &["install", "-r", local], limit)?;
        return Ok(format!("{name} 설치 완료"));
    }
    let remote = format!("/sdcard/Download/{name}");
    adb.on(&session.serial, &["push", local, &remote], limit)?;
    session.send(Control::ScanFile(remote));
    Ok(format!("{name} → 폰의 Download 폴더에 저장"))
}

fn wait_for_pairing(adb: &Adb) -> Result<Vec<String>> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let found: Vec<_> = adb.services()?.into_iter().filter(|s| s.pairing).map(|s| s.addr).collect();
        if !found.is_empty() {
            return Ok(found);
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!(
        "폰의 페어링 화면을 찾지 못했습니다. 같은 Wi-Fi인지, ‘페어링 코드로 기기 페어링’ 화면이 열려 있는지 확인해 주세요"
    )
}

fn is_addr(serial: &str) -> bool {
    serial.parse::<SocketAddr>().is_ok()
}

/// 포트가 바뀌어도 찾을 수 있도록 무선 기기는 GUID로 기억한다.
fn device_id(serial: &str, services: &[Service]) -> String {
    if let Some((guid, _)) = serial.split_once("._adb-tls-connect") {
        return guid.into();
    }
    services.iter().find(|s| !s.pairing && s.addr == serial).map_or_else(|| serial.into(), |s| s.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_ids_are_stable() {
        let s = [Service { name: "adb-R3-x".into(), pairing: false, addr: "10.0.0.2:4000".into() }];
        assert_eq!(device_id("10.0.0.2:4000", &s), "adb-R3-x");
        assert_eq!(device_id("adb-R3-x._adb-tls-connect._tcp", &[]), "adb-R3-x");
        assert_eq!(device_id("R3CX", &s), "R3CX");
    }

    fn wait<T>(m: &Manager, what: &str, f: impl Fn(&State) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(25);
        while Instant::now() < end {
            if let Some(v) = f(&m.state()) {
                return v;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("{what}: {:?}", m.state().notice.as_ref().map(|n| n.text.clone()));
    }

    /// 실제 기기 필요: `GM_SERIAL=... cargo test live_reconnect -- --ignored`
    #[test]
    #[ignore]
    fn live_reconnect() {
        let id = std::env::var("GM_SERIAL").unwrap();
        let m = Manager::spawn(Config { device_id: Some(id), clipboard_sync: false, ..Config::default() }, None, || {});
        let first = wait(&m, "첫 연결", |s| s.session.clone());
        first.stop();
        let second = wait(&m, "재연결", |s| s.session.clone().filter(|n| !Arc::ptr_eq(n, &first)));
        m.send(Command::SendFile("README.md".into()));
        wait(&m, "파일 전송", |s| s.notice.clone().filter(|n| n.text.contains("Download")));
        m.send(Command::Close);
        wait(&m, "닫기", |s| (s.session.is_none() && !s.want_open).then_some(()));
        assert!(!second.alive());
        thread::sleep(POLL * 2);
        assert!(m.state().session.is_none(), "직접 닫은 화면은 다시 열리면 안 된다");
    }

    /// 폰에 페어링 코드 화면을 열고: `GM_PAIR=ip:port GM_CODE=123456 GM_CONNECT=ip:port`
    #[test]
    #[ignore]
    fn live_pair() {
        let var = |k| std::env::var(k).unwrap();
        let m = Manager::spawn(Config { clipboard_sync: false, ..Config::default() }, None, || {});
        m.send(Command::Pair { code: "000000".into(), addr: Some(var("GM_BAD_PAIR")) });
        wait(&m, "잘못된 코드 거부", |s| s.notice.clone().filter(|n| n.error));
        m.send(Command::Pair { code: var("GM_CODE"), addr: Some(var("GM_PAIR")) });
        let id = wait(&m, "페어링", |s| s.config.device_id.clone());
        assert!(id.starts_with("adb-"), "{id}");
        m.send(Command::Connect(var("GM_CONNECT")));
        let s = wait(&m, "무선 연결", |s| s.session.clone());
        assert_eq!(s.serial, var("GM_CONNECT"));
        s.stop();
    }
}
