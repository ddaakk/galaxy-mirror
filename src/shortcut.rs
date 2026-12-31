//! 폰 앱마다 만드는 맥 앱. 자기 아이콘과 이름으로 Dock에 뜨고 따로 실행된다.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{adb::Adb, session::AppInfo};

const ICON_HELPER: &[u8] = include_bytes!("../assets/app-icon.dex");
const MANIFEST: &str = "Contents/Resources/phone-app.json";
const ICON: &str = "Contents/Resources/icon.icns";
const EXE: &str = "Contents/MacOS/galaxy-mirror";

/// 번들 안에 적어 두는 정보. 이 파일이 있으면 앱 하나만 띄우는 모드로 실행된다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shortcut {
    pub name: String,
    pub package: String,
    /// 이 번들을 만든 본체 실행 파일과 그 버전.
    source: PathBuf,
    stamp: String,
}

impl Shortcut {
    /// 지금 실행 중인 것이 폰 앱 번들이면 그 정보.
    pub fn current() -> Option<Self> {
        Self::read(&current_bundle()?)
    }

    fn read(bundle: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(bundle.join(MANIFEST)).ok()?).ok()
    }

    /// 본체가 새로 빌드됐으면 이 번들도 갱신하고 다시 실행한다. 참이면 지금 프로세스는 끝내야 한다.
    pub fn refresh(&self) -> Result<bool> {
        let bundle = current_bundle().context("앱 번들이 아닙니다")?;
        // 본체를 옮기거나 지웠으면 가진 것으로 계속 쓴다.
        let Ok(stamp) = stamp(&self.source) else { return Ok(false) };
        if stamp == self.stamp {
            return Ok(false);
        }
        let icon = fs::read(bundle.join(ICON))?;
        write_bundle(&bundle, &Self { stamp, ..self.clone() }, &icon)?;
        launch(&bundle, true)?;
        Ok(true)
    }
}

/// 필요하면 번들을 만들고 실행한다. 이미 떠 있으면 그 창이 앞으로 나온다.
pub fn open(adb: &Adb, serial: &str, app: &AppInfo) -> Result<()> {
    let source = std::env::current_exe()?.canonicalize()?;
    let home = std::env::home_dir().context("홈 폴더를 찾을 수 없습니다")?;
    let dir = home.join("Applications/Galaxy Mirror");
    fs::create_dir_all(&dir)?;
    let wanted = Shortcut { name: app.name.clone(), package: app.package.clone(), stamp: stamp(&source)?, source };
    let bundle = place(&dir, app)?;
    if Shortcut::read(&bundle).as_ref() != Some(&wanted) {
        let icon = icns(&fetch_icon(adb, serial, &app.package)?);
        write_bundle(&bundle, &wanted, &icon)?;
    }
    launch(&bundle, false)
}

fn current_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = exe.ancestors().nth(3)?;
    (bundle.join(EXE) == exe).then(|| bundle.to_owned())
}

/// 이 앱의 번들 위치. 우리가 이 앱용으로 만든 것이 아니면 덮어쓰지 않는다.
fn place(dir: &Path, app: &AppInfo) -> Result<PathBuf> {
    let name = file_name(&app.name);
    for name in [name.clone(), format!("{name} ({})", app.package)] {
        let path = dir.join(format!("{name}.app"));
        if !path.exists() || Shortcut::read(&path).is_some_and(|s| s.package == app.package) {
            return Ok(path);
        }
    }
    bail!("{}에 이름이 같은 다른 앱이 있습니다", dir.display())
}

fn file_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c == '/' || c == ':' || c.is_control() { ' ' } else { c }).collect();
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace()).chars().take(60).collect::<String>();
    if clean.is_empty() { "앱".into() } else { clean }
}

fn stamp(exe: &Path) -> Result<String> {
    let meta = fs::metadata(exe)?;
    Ok(format!("{}-{}", meta.len(), meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos()))
}

/// 옆에 완성한 다음 바꿔 넣는다. 중간에 실패해도 쓰던 앱은 그대로다.
fn write_bundle(bundle: &Path, info: &Shortcut, icon: &[u8]) -> Result<()> {
    let parent = bundle.parent().context("번들 위치가 잘못되었습니다")?;
    let work = parent.join(format!(".{}-{}", info.package, std::process::id()));
    let _ = fs::remove_dir_all(&work);
    let result = (|| {
        let new = work.join("new.app");
        fs::create_dir_all(new.join("Contents/MacOS"))?;
        fs::create_dir_all(new.join("Contents/Resources"))?;
        fs::copy(&info.source, new.join(EXE))?;
        let adb = info.source.with_file_name("../Resources/adb");
        if adb.is_file() {
            fs::copy(adb, new.join("Contents/Resources/adb"))?;
        }
        fs::write(new.join(ICON), icon)?;
        fs::write(new.join(MANIFEST), serde_json::to_vec_pretty(info)?)?;
        fs::write(new.join("Contents/Info.plist"), plist(info))?;
        let out = Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(&new).output()?;
        ensure!(out.status.success(), "앱에 서명하지 못했습니다: {}", String::from_utf8_lossy(&out.stderr).trim());
        if bundle.exists() {
            fs::rename(bundle, work.join("old.app"))?;
        }
        if let Err(e) = fs::rename(&new, bundle) {
            let _ = fs::rename(work.join("old.app"), bundle);
            return Err(e.into());
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

fn launch(bundle: &Path, new_instance: bool) -> Result<()> {
    let mut open = Command::new("/usr/bin/open");
    if new_instance {
        open.arg("-n");
    }
    let out = open.arg(bundle).output()?;
    ensure!(out.status.success(), "앱을 실행하지 못했습니다: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

fn plist(info: &Shortcut) -> String {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    // 번들 ID에는 영문, 숫자, -, .만 쓸 수 있다.
    let id = info.package.replace('_', "-");
    let name = escape(&info.name);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.galaxy-mirror.app.{id}</string>
<key>CFBundleName</key><string>{name}</string>
<key>CFBundleDisplayName</key><string>{name}</string>
<key>CFBundleExecutable</key><string>galaxy-mirror</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>같은 Wi-Fi의 갤럭시를 찾아 화면을 연결합니다.</string>
<key>NSBonjourServices</key><array><string>_adb-tls-pairing._tcp</string><string>_adb-tls-connect._tcp</string></array>
</dict></plist>
"#
    )
}

fn fetch_icon(adb: &Adb, serial: &str, package: &str) -> Result<Vec<u8>> {
    // 폰의 셸을 거치므로 패키지 이름에 쓸 수 있는 글자만 받는다.
    ensure!(package.chars().all(|c| c.is_ascii_alphanumeric() || "._".contains(c)), "패키지 이름이 이상합니다");
    let tag = format!("galaxy-mirror-icon-{}-{package}.dex", std::process::id());
    let local = std::env::temp_dir().join(&tag);
    fs::write(&local, ICON_HELPER)?;
    let remote = format!("/data/local/tmp/{tag}");
    let pushed = adb.on(serial, &["push", local.to_str().context("임시 폴더 경로")?, &remote], Duration::from_secs(20));
    let _ = fs::remove_file(&local);
    pushed?;
    let script = format!("CLASSPATH={remote} app_process / AppIcon {package} 2>/dev/null; rm -f {remote}");
    let png = adb.run_bytes(&["-s", serial, "exec-out", &script], Duration::from_secs(20))?;
    ensure!(png.starts_with(b"\x89PNG\r\n\x1a\n") && png.ends_with(b"IEND\xaeB`\x82"), "앱 아이콘을 받지 못했습니다");
    Ok(png)
}

/// 1024px PNG 하나를 담은 icns. 작은 크기는 맥이 줄여 쓴다.
fn icns(png: &[u8]) -> Vec<u8> {
    let entry = png.len() as u32 + 8;
    [b"icns", &(entry + 8).to_be_bytes()[..], b"ic10", &entry.to_be_bytes(), png].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, package: &str) -> AppInfo {
        AppInfo { name: name.into(), package: package.into(), system: false }
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(file_name("카카오톡"), "카카오톡");
        assert_eq!(file_name("a/b:c"), "a b c");
        assert_eq!(file_name("../숨김"), "숨김");
        assert_eq!(file_name("..."), "앱");
    }

    #[test]
    fn bundle_is_signed_replaced_and_never_clobbers_others() {
        let dir = std::env::temp_dir().join(format!("gm-shortcut-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = std::env::current_exe().unwrap();
        let a = app("A&B <톡>", "com.example.a_b");
        let mut info = Shortcut { name: a.name.clone(), package: a.package.clone(), source, stamp: "1".into() };
        let path = place(&dir, &a).unwrap();
        for stamp in ["1", "2"] {
            info.stamp = stamp.into();
            write_bundle(&path, &info, &icns(b"png")).unwrap();
            assert_eq!(Shortcut::read(&path).as_ref(), Some(&info));
            let ok = |cmd: &str, args: &[&str], p: &Path| {
                Command::new(cmd).args(args).arg(p).output().unwrap().status.success()
            };
            assert!(ok("/usr/bin/codesign", &["--verify", "--strict"], &path));
            assert!(ok("/usr/bin/plutil", &["-lint"], &path.join("Contents/Info.plist")));
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "작업 폴더가 남았다");
        assert_eq!(place(&dir, &a).unwrap(), path);
        // 이름만 같은 다른 앱은 다른 자리에 만든다.
        assert_ne!(place(&dir, &app(&a.name, "com.other")).unwrap(), path);
        fs::remove_dir_all(&dir).unwrap();
    }
}
