mod adb;
mod app;
mod check;
mod clipboard;
mod config;
mod decoder;
mod input;
mod language;
mod manager;
mod protocol;
mod session;
mod shortcut;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--check") {
        return check::run(&args[1..]);
    }
    if let [flag, serial, package, name] = &args[..]
        && flag == "--open-app"
    {
        let app = session::AppInfo { name: name.clone(), package: package.clone(), system: false };
        return shortcut::open(&adb::Adb::locate()?, serial, &app);
    }
    if let Some(shortcut) = shortcut::Shortcut::current() {
        match shortcut.refresh() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => eprintln!("앱을 갱신하지 못해 이전 버전으로 엽니다: {e:#}"),
        }
        return app::run_phone_app(shortcut);
    }
    app::run()
}
