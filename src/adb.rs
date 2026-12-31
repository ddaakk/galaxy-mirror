//! adb 실행 파일 래퍼: 페어링, mDNS 탐색, 기기 목록.

use std::{
    env,
    io::Read,
    net::{IpAddr, SocketAddr, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub model: String,
}

impl Device {
    pub fn ready(&self) -> bool {
        self.state == "device"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub name: String,
    pub pairing: bool,
    pub addr: String,
}

#[derive(Clone)]
pub struct Adb {
    path: PathBuf,
}

impl Adb {
    /// 앱 번들 → ADB 환경 변수 → 안드로이드 SDK → PATH 순으로 찾는다.
    pub fn locate() -> Result<Self> {
        let mut candidates = Vec::new();
        if let Ok(exe) = env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join("../Resources/adb"));
        }
        candidates.extend(env::var_os("ADB").map(PathBuf::from));
        for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            candidates.extend(env::var_os(var).map(|p| PathBuf::from(p).join("platform-tools/adb")));
        }
        if let Some(home) = env::home_dir() {
            candidates.push(home.join("Library/Android/sdk/platform-tools/adb"));
        }
        if let Some(path) = env::var_os("PATH") {
            candidates.extend(env::split_paths(&path).map(|p| p.join("adb")));
        }
        candidates.extend(["/opt/homebrew/bin/adb", "/usr/local/bin/adb"].map(PathBuf::from));
        let path = candidates
            .into_iter()
            .find(|p| p.is_file())
            .context("adb를 찾을 수 없습니다. Android platform-tools를 설치해 주세요.")?;
        Ok(Self { path })
    }

    pub fn start_server(&self) -> Result<()> {
        // 데몬이 파이프를 물려받지 않도록 출력을 연결하지 않는다.
        let status = Command::new(&self.path)
            .arg("start-server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            bail!("adb 서버를 시작하지 못했습니다");
        }
        Ok(())
    }

    /// 표준 출력을 돌려준다. 실패하거나 시간이 넘으면 오류.
    pub fn run(&self, args: &[&str], timeout: Duration) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run_bytes(args, timeout)?).into_owned())
    }

    pub fn run_bytes(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
        let mut child = Command::new(&self.path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("adb 실행 실패")?;
        let out = drain(child.stdout.take().unwrap());
        let err = drain(child.stderr.take().unwrap());
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("adb 응답 시간이 초과되었습니다");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let out = out.join().unwrap_or_default();
        if !status.success() {
            let err = err.join().unwrap_or_default();
            let (out, err) = (String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
            bail!("{}", if err.trim().is_empty() { out.trim() } else { err.trim() });
        }
        Ok(out)
    }

    pub fn on(&self, serial: &str, args: &[&str], timeout: Duration) -> Result<String> {
        self.run(&[&["-s", serial], args].concat(), timeout)
    }

    pub fn spawn_shell(&self, serial: &str, args: &[String]) -> Result<Child> {
        Command::new(&self.path)
            .args(["-s", serial, "shell"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("폰의 미러링 서버를 실행하지 못했습니다")
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        Ok(parse_devices(&self.run(&["devices", "-l"], Duration::from_secs(5))?))
    }

    pub fn services(&self) -> Result<Vec<Service>> {
        Ok(parse_services(&self.run(&["mdns", "services"], Duration::from_secs(5))?))
    }

    /// 성공하면 이후 재연결에 쓰는 기기 GUID를 돌려준다.
    pub fn pair(&self, addr: &str, code: &str) -> Result<Option<String>> {
        let out = self.run(&["pair", addr, code], Duration::from_secs(20))?;
        if !out.contains("Successfully paired") {
            bail!("{}", out.trim());
        }
        Ok(parse_guid(&out))
    }

    /// 저장된 GUID(`adb-<하드웨어 시리얼>-<임의값>`)가 이 기기의 것인지 폰에 직접 물어본다.
    pub fn verify(&self, id: &str, serial: &str) -> bool {
        self.on(serial, &["shell", "getprop", "ro.serialno"], Duration::from_secs(4))
            .is_ok_and(|hw| guid_has_serial(id, hw.trim()))
    }

    pub fn disconnect(&self, addr: &str) {
        let _ = self.run(&["disconnect", addr], Duration::from_secs(4));
    }

    pub fn connect(&self, addr: &str) -> Result<()> {
        // adb connect는 실패해도 종료 코드가 0일 수 있다.
        let out = self.run(&["connect", addr], Duration::from_secs(8))?;
        if !out.contains("connected to") {
            bail!("{}", out.trim());
        }
        Ok(())
    }
}

fn drain(mut r: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = r.read_to_end(&mut v);
        v
    })
}

fn parse_devices(out: &str) -> Vec<Device> {
    out.lines()
        .filter(|l| !l.starts_with("List of") && !l.starts_with('*'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (serial, state) = (it.next()?, it.next()?);
            let model = it.find_map(|kv| kv.strip_prefix("model:")).unwrap_or(serial);
            Some(Device { serial: serial.into(), state: state.into(), model: model.replace('_', " ") })
        })
        .collect()
}

fn parse_services(out: &str) -> Vec<Service> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (name, ty, addr) = (it.next()?, it.next()?, it.next()?);
            let pairing = match ty.trim_end_matches('.') {
                "_adb-tls-pairing._tcp" => true,
                "_adb-tls-connect._tcp" => false,
                _ => return None,
            };
            Some(Service { name: name.into(), pairing, addr: addr.into() })
        })
        .collect()
}

fn parse_guid(out: &str) -> Option<String> {
    let rest = out.split_once("[guid=")?.1;
    Some(rest.split_once(']')?.0.to_owned())
}

fn guid_has_serial(id: &str, hw: &str) -> bool {
    !hw.is_empty()
        && id.strip_prefix("adb-").and_then(|r| r.strip_prefix(hw)).is_some_and(|r| r.is_empty() || r.starts_with('-'))
}

/// 무선 디버깅은 30000~49999 중 임의 포트를 쓴다. 열린 포트를 모두 돌려준다.
pub fn scan_ports(ip: IpAddr) -> Vec<u16> {
    const FIRST: u32 = 30000;
    const END: u32 = 50000;
    let next = AtomicU32::new(FIRST);
    let found = Mutex::new(Vec::new());
    thread::scope(|scope| {
        // GUI 앱의 기본 파일 한도(256)를 넘지 않는 수.
        for _ in 0..160 {
            let _ = thread::Builder::new().stack_size(64 * 1024).spawn_scoped(scope, || {
                loop {
                    let port = next.fetch_add(1, Ordering::Relaxed);
                    if port >= END {
                        break;
                    }
                    let addr = SocketAddr::new(ip, port as u16);
                    if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                        found.lock().unwrap().push(port as u16);
                    }
                }
            });
        }
    });
    found.into_inner().unwrap()
}

/// 저장된 기기 id(GUID 또는 시리얼)가 이 시리얼을 가리키는지 확인한다.
pub fn is_same_device(id: &str, serial: &str, services: &[Service]) -> bool {
    serial == id
        || serial.strip_prefix(id).is_some_and(|r| r.starts_with('.'))
        || services.iter().any(|s| !s.pairing && s.name == id && s.addr == serial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices() {
        let d = parse_devices(
            "* daemon started successfully\nList of devices attached\n\
             192.168.0.7:41235      device product:e3q model:SM_S928N device:e3q transport_id:3\n\
             R3CX offline transport_id:1\n\n",
        );
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].model, "SM S928N");
        assert!(d[0].ready() && !d[1].ready());
        assert_eq!(d[1].model, "R3CX");
    }

    #[test]
    fn services_and_matching() {
        let s = parse_services(
            "List of discovered mdns services\n\
             adb-R3CX-abc\t_adb-tls-connect._tcp\t192.168.0.7:41235\n\
             adb-R3CX-abc\t_adb-tls-pairing._tcp.\t192.168.0.7:37001\n\
             x\t_adb._tcp\t1.2.3.4:5555\n",
        );
        assert_eq!(s.len(), 2);
        assert!(!s[0].pairing && s[1].pairing);
        assert!(is_same_device("adb-R3CX-abc", "192.168.0.7:41235", &s));
        assert!(!is_same_device("adb-R3CX-abc", "192.168.0.7:37001", &s));
        assert!(is_same_device("adb-R3CX-abc", "adb-R3CX-abc._adb-tls-connect._tcp", &[]));
        assert!(!is_same_device("adb-R3CX", "adb-R3CX-abc._adb-tls-connect._tcp", &[]));
    }

    #[test]
    fn guid_serial() {
        assert!(guid_has_serial("adb-R3CX-abc", "R3CX"));
        assert!(!guid_has_serial("adb-R3CX-abc", "R3C"));
        assert!(!guid_has_serial("adb-R3CX-abc", ""));
    }

    #[test]
    fn guid() {
        let out = "Successfully paired to 192.168.0.7:37001 [guid=adb-R3CX-abc]\n";
        assert_eq!(parse_guid(out).as_deref(), Some("adb-R3CX-abc"));
        assert_eq!(parse_guid("Failed"), None);
    }
}
