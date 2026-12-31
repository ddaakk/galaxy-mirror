use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, EventFilter, FontData, FontDefinitions, FontFamily, Frame, Id, Key,
    Layout, Margin, Panel, Rect, RichText, Sense, Stroke, TextEdit, TextureHandle, TextureOptions, Ui, Vec2,
    ViewportBuilder, ViewportCommand, ViewportId, WindowLevel, pos2, vec2,
};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use crate::{
    clipboard::Watcher,
    config::Config,
    input::{Mapper, language_key},
    language::mac_is_korean,
    manager::{Command, Manager, Notice},
    protocol::{Control, key},
    session::Session,
    shortcut::Shortcut,
};

const ACCENT: Color32 = Color32::from_rgb(38, 110, 235);
const MUTED: Color32 = Color32::from_gray(150);
const BAR: f32 = 40.0;
const START_SIZE: Vec2 = vec2(400.0, 640.0);
const NOTICE_TIME: Duration = Duration::from_secs(6);

enum Action {
    Open,
    Settings,
    Quit,
}

struct Tray {
    _icon: TrayIcon,
    _hotkeys: Option<GlobalHotKeyManager>,
}

struct App {
    manager: Manager,
    actions: mpsc::Receiver<Action>,
    _tray: Tray,
    screen: Screen,
    /// 앱 고르기 창의 검색어.
    picker: Option<String>,
    code: String,
    address: String,
    draft: Option<Config>,
    display_off: bool,
    quitting: bool,
    hidden: bool,
    screenshot: Option<PathBuf>,
}

pub fn run() -> Result<()> {
    let config = Config::load();
    let level = if config.always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Galaxy Mirror")
            .with_inner_size(START_SIZE)
            .with_min_inner_size([240.0, 240.0])
            .with_window_level(level),
        ..Default::default()
    };
    eframe::run_native("galaxy-mirror", options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, config)?))))
        .map_err(|e| anyhow!("{e}"))
}

impl App {
    fn new(ctx: &egui::Context, config: Config) -> Result<Self> {
        style(ctx);
        let (tx, actions) = mpsc::channel();
        let tray = tray(ctx, tx)?;
        let repaint = ctx.clone();
        Ok(Self {
            manager: Manager::spawn(config, None, move || repaint.request_repaint_of(ViewportId::ROOT)),
            actions,
            _tray: tray,
            screen: Screen::default(),
            picker: None,
            code: String::new(),
            address: String::new(),
            draft: None,
            display_off: false,
            quitting: false,
            hidden: false,
            // 개발용: 창 내용을 PNG로 저장하고 종료한다.
            screenshot: std::env::var_os("GALAXY_MIRROR_SCREENSHOT").map(Into::into),
        })
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    fn mirror(&mut self, ui: &mut Ui, session: &Session) {
        self.toolbar(ui, session);
        let input = self.draft.is_none() && self.picker.is_none();
        self.screen.show(ui, session, input);
    }

    /// 미러링 중 앱 창을 여는 동안 진행 상황을 보여 준다.
    fn show_busy(&self, ctx: &egui::Context) {
        let s = self.manager.state();
        if s.session.is_some()
            && self.picker.is_none()
            && let Some(text) = s.busy.clone()
        {
            toast(ctx, &text, Color32::from_gray(50));
        }
    }

    fn app_picker(&mut self, ctx: &egui::Context) {
        let Some(query) = &mut self.picker else { return };
        let (apps, busy) = {
            let s = self.manager.state();
            (s.apps.clone(), s.busy.clone())
        };
        let mut chosen = None;
        let mut reload = false;
        let modal = egui::Modal::new(Id::unique("apps")).show(ctx, |ui| {
            let room = ctx.content_rect();
            ui.set_width((room.width() - 70.0).clamp(160.0, 340.0));
            ui.label(RichText::new("앱을 새 창으로 열기").size(18.0).strong());
            ui.add_space(4.0);
            let edit = ui.add(TextEdit::singleline(query).hint_text("앱 이름 검색").desired_width(f32::INFINITY));
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !entered {
                edit.request_focus();
            }
            let needle = query.trim().to_lowercase();
            let found: Vec<_> = apps
                .iter()
                .filter(|a| a.name.to_lowercase().contains(&needle) || a.package.contains(&needle))
                .collect();
            if entered {
                chosen = found.first().map(|a| (*a).clone());
            }
            egui::ScrollArea::vertical().max_height((room.height() - 220.0).max(80.0)).auto_shrink([false, true]).show(
                ui,
                |ui| {
                    for a in &found {
                        let size = vec2(ui.available_width(), 30.0);
                        let button = Button::new(&a.name).frame_when_inactive(false).truncate().min_size(size);
                        if ui.add(button).on_hover_text(&a.package).clicked() {
                            chosen = Some((*a).clone());
                        }
                    }
                },
            );
            if apps.is_empty() {
                ui.horizontal(|ui| {
                    if busy.is_some() {
                        ui.spinner();
                    }
                    ui.label(busy.as_deref().unwrap_or("앱 목록이 없습니다."));
                });
            } else if found.is_empty() {
                ui.label("찾는 앱이 없습니다.");
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                reload = ui.add_enabled(busy.is_none(), Button::new("새로고침")).clicked();
                ui.button("취소").clicked()
            })
            .inner
        });
        if reload {
            self.manager.send(Command::ListApps);
        }
        let done = chosen.is_some() || modal.inner || modal.should_close();
        if let Some(app) = chosen {
            self.manager.send(Command::OpenApp(app));
        }
        if done {
            self.picker = None;
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, session: &Session) {
        let button = bar_button;
        bar(ui, |ui| {
            if button(ui, "뒤로", "오른쪽 클릭 또는 Esc") {
                session.press(key::BACK);
            }
            if button(ui, "홈", "가운데 클릭") {
                session.press(key::HOME);
            }
            if button(ui, "최근", "최근 앱") {
                session.press(key::APP_SWITCH);
            }
            if button(ui, "한/영", "맥의 한/영 전환을 따라갑니다. 폰만 바꾸려면 누르세요") {
                language_key().into_iter().for_each(|c| session.send(c));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("더보기", |ui| {
                    if ui.button("앱을 새 창으로 열기…").clicked() {
                        self.picker = Some(String::new());
                        if self.manager.state().apps.is_empty() {
                            self.manager.send(Command::ListApps);
                        }
                    }
                    ui.separator();
                    let label = if self.display_off { "폰 화면 켜기" } else { "폰 화면만 끄기" };
                    if ui.button(label).clicked() {
                        self.display_off = !self.display_off;
                        session.send(Control::DisplayPower(!self.display_off));
                    }
                    if ui.button("폰 깨우기").clicked() {
                        session.press(key::WAKEUP);
                    }
                    if ui.button("전원 버튼").clicked() {
                        session.press(key::POWER);
                    }
                    if ui.button("화면 회전").clicked() {
                        session.send(Control::Rotate);
                    }
                    ui.separator();
                    if ui.button("설정…").clicked() {
                        self.draft = Some(self.manager.state().config.clone());
                    }
                    if ui.button("연결 끊기").clicked() {
                        self.manager.send(Command::Close);
                    }
                });
                if button(ui, "소리+", "음량 높이기") {
                    session.press(key::VOLUME_UP);
                }
                if button(ui, "소리−", "음량 낮추기") {
                    session.press(key::VOLUME_DOWN);
                }
            });
        });
    }

    fn connect_screen(&mut self, ui: &mut Ui) {
        let (devices, busy, waiting, name) = {
            let s = self.manager.state();
            (s.devices.clone(), s.busy.clone(), s.want_open, s.config.device_name.clone())
        };
        let frame = Frame::new().fill(ui.visuals().panel_fill).inner_margin(24);
        CentralPanel::default().frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.label(RichText::new("갤럭시 연결").size(24.0).strong());
                ui.add_space(6.0);
                if let Some(busy) = &busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(busy);
                    });
                } else if waiting {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("{} 기다리는 중", name.as_deref().unwrap_or("폰")));
                        if ui.button("그만").clicked() {
                            self.manager.send(Command::Close);
                        }
                    });
                    ui.label(RichText::new("같은 Wi-Fi에서 무선 디버깅을 켜면 자동으로 열립니다.").color(MUTED));
                } else {
                    ui.label(RichText::new("맥과 폰을 같은 Wi-Fi에 연결해 주세요.").color(MUTED));
                }

                let ready: Vec<_> = devices.iter().filter(|d| d.ready()).collect();
                if !ready.is_empty() {
                    heading(ui, "연결된 기기");
                    for d in ready {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(&d.model);
                                ui.label(RichText::new(&d.serial).small().color(MUTED));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.add_enabled(busy.is_none(), Button::new("화면 열기")).clicked() {
                                    self.manager.send(Command::Open(Some(d.serial.clone())));
                                }
                            });
                        });
                    }
                }
                if devices.iter().any(|d| d.state == "unauthorized") {
                    ui.add_space(8.0);
                    ui.label("폰에 뜬 ‘USB 디버깅을 허용할까요?’에서 허용을 눌러 주세요.");
                }

                heading(ui, "처음 연결하기");
                ui.label("1. 폰의 설정 → 개발자 옵션 → 무선 디버깅을 켭니다.");
                ui.label("2. ‘페어링 코드로 기기 페어링’을 엽니다.");
                ui.label("3. 폰에 보이는 6자리 코드를 입력합니다.");
                ui.add_space(8.0);
                let edit = ui.add(
                    TextEdit::singleline(&mut self.code)
                        .hint_text("000000")
                        .font(egui::FontId::monospace(26.0))
                        .char_limit(6)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(12, 8)),
                );
                self.code.retain(|c| c.is_ascii_digit());
                ui.add_space(4.0);
                let ok = self.code.len() == 6 && busy.is_none();
                let text = RichText::new("페어링하고 열기").color(Color32::WHITE);
                let size = vec2(ui.available_width(), 38.0);
                let clicked = ui.add_enabled_ui(ok, |ui| ui.add_sized(size, Button::new(text).fill(ACCENT)).clicked()).inner;
                let entered = ok && edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if clicked || entered {
                    let addr = self.address.trim();
                    let addr = (!addr.is_empty()).then(|| addr.to_owned());
                    self.manager.send(Command::Pair { code: std::mem::take(&mut self.code), addr });
                    self.address.clear();
                }

                ui.add_space(12.0);
                ui.collapsing("폰을 자동으로 찾지 못할 때", |ui| {
                    ui.label("페어링 화면의 IP 주소와 포트를 넣고 코드로 페어링하세요. 이미 페어링한 폰은 무선 디버깅 화면의 주소로 바로 연결합니다.");
                    ui.add(TextEdit::singleline(&mut self.address).hint_text("192.168.0.10:37123").desired_width(f32::INFINITY));
                    let valid = self.address.trim().parse::<std::net::SocketAddr>().is_ok();
                    if ui.add_enabled(valid && busy.is_none(), Button::new("페어링한 폰에 연결")).clicked() {
                        self.manager.send(Command::Connect(self.address.trim().to_owned()));
                    }
                });
                ui.collapsing("개발자 옵션이 안 보일 때", |ui| {
                    ui.label("설정 → 휴대전화 정보 → 소프트웨어 정보에서 빌드번호를 7번 누르세요.");
                });
                ui.add_space(8.0);
                if ui.button("설정…").clicked() {
                    self.draft = Some(self.manager.state().config.clone());
                }
            });
        });
    }

    fn settings(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.draft else { return };
        let (mut save, mut cancel) = (false, false);
        egui::Modal::new(Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(210.0);
            ui.label(RichText::new("설정").size(18.0).strong());
            ui.add_space(8.0);
            egui::ComboBox::from_label("화질")
                .selected_text(match c.max_size {
                    0 => "원본",
                    s if s >= 1920 => "높음",
                    _ => "보통",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.max_size, 1280, "보통");
                    ui.selectable_value(&mut c.max_size, 1920, "높음");
                    ui.selectable_value(&mut c.max_size, 0, "원본");
                });
            ui.add(egui::Slider::new(&mut c.mbps, 2..=32).text("Mbps"));
            ui.checkbox(&mut c.clipboard_sync, "맥과 폰의 클립보드 함께 쓰기");
            ui.checkbox(&mut c.always_on_top, "창을 항상 위에");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                save = ui.button("저장").clicked();
                cancel = ui.button("취소").clicked();
            });
        });
        if save {
            let level = if c.always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            self.manager.send(Command::SetConfig(c.clone()));
        }
        if save || cancel {
            self.draft = None;
        }
    }
}

/// 폰 화면 하나를 그리고 입력을 보낸다. 기본 창과 앱 창이 함께 쓴다.
#[derive(Default)]
struct Screen {
    app: bool,
    /// 폰에 마지막으로 맞춘 언어.
    korean: Option<bool>,
    clipboard: Watcher,
    mapper: Mapper,
    texture: Option<TextureHandle>,
    video: [usize; 2],
}

impl Screen {
    /// 연결이 끊기면 화면을 비운다. 다시 연결됐을 때 이미 보낸 글을 또 보내지 않도록 클립보드는 기억한다.
    fn reset(&mut self) {
        *self = Self { app: self.app, clipboard: self.clipboard, ..Self::default() };
    }

    fn receive(&mut self, ctx: &egui::Context, session: &Session) {
        let Some(image) = session.take_frame() else { return };
        let size = image.resolution();
        match &mut self.texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("phone", image, TextureOptions::LINEAR)),
        }
        if size != self.video {
            self.video = size;
            let screen = ctx.input(|i| i.viewport().monitor_size).unwrap_or(vec2(1280.0, 800.0));
            let video = vec2(size[0] as f32, size[1] as f32);
            let room = vec2(screen.x * 0.7, screen.y * 0.82 - BAR);
            let scale = (room.x / video.x).min(room.y / video.y).min(1.0);
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(video * scale + vec2(0.0, BAR)));
        }
    }

    /// `input`이 거짓이면 위에 뜬 설정 창 등이 키 입력을 받는다.
    fn show(&mut self, ui: &mut Ui, session: &Session, input: bool) {
        CentralPanel::default().frame(Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
            let area = ui.max_rect();
            let Some(texture) = &self.texture else {
                ui.centered_and_justified(|ui| ui.spinner());
                return;
            };
            let video = vec2(self.video[0] as f32, self.video[1] as f32);
            let scale = (area.width() / video.x).min(area.height() / video.y);
            let rect = Rect::from_center_size(area.center(), video * scale);
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().image(texture.id(), rect, uv, Color32::WHITE);

            let id = ui.scope_id().with("phone");
            let response = ui.interact(rect, id, Sense::click_and_drag());
            if !input {
                return;
            }
            let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            ui.memory_mut(|m| {
                m.request_focus(id);
                m.set_focus_lock_filter(id, filter);
            });
            // 맥 입력기는 켜지 않는다. 한글은 폰의 키보드 앱이 조합한다.
            let (events, focused) = ui.input(|i| (i.events.clone(), i.viewport().focused == Some(true)));
            if focused {
                // 맥에서 한/영을 바꾸면 폰도 따라 바꾼다. 전환 알림이 오지 않으므로 주기적으로 본다.
                let korean = mac_is_korean();
                if self.korean != Some(korean) {
                    self.korean = Some(korean);
                    session.set_language(korean);
                }
                // 맥에서 복사한 글을 폰에도 담아 둔다. 폰을 쓰지 않을 때는 보내지 않도록 창이 앞에 있을 때만 본다.
                if session.clipboard_sync
                    && let Some(text) = self.clipboard.changed()
                {
                    session.send(Control::SetClipboard { text, paste: false });
                }
                ui.ctx().request_repaint_after(Duration::from_millis(150));
            } else {
                self.korean = None; // 그동안 폰이나 다른 창에서 바뀌었을 수 있다.
            }
            for c in self.mapper.map(&events, rect, self.video, response.contains_pointer()) {
                // 앱 창에는 홈 화면이 없다.
                if self.app && matches!(c, Control::Key { code: key::HOME, .. }) {
                    continue;
                }
                session.send(c);
            }
        });
    }
}

fn stop(manager: &Manager) {
    if let Some(s) = manager.state().session.take() {
        s.stop();
    }
}

/// 폰 앱 하나만 띄우는 창. 앱마다 독립된 프로세스로 실행된다.
struct PhoneApp {
    name: String,
    manager: Manager,
    screen: Screen,
}

pub fn run_phone_app(app: Shortcut) -> Result<()> {
    let config = Config::load();
    let level = if config.always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(&app.name)
            // 비워 두면 번들의 아이콘을 쓴다.
            .with_icon(egui::IconData::default())
            .with_inner_size([360.0, 720.0 + BAR])
            .with_min_inner_size([200.0, 240.0])
            .with_window_level(level),
        ..Default::default()
    };
    let name = app.name.clone();
    let create = move |cc: &eframe::CreationContext<'_>| {
        style(&cc.egui_ctx);
        let repaint = cc.egui_ctx.clone();
        let manager = Manager::spawn(config, Some(app.package), move || repaint.request_repaint());
        let screen = Screen { app: true, ..Screen::default() };
        Ok(Box::new(PhoneApp { name: app.name, manager, screen }) as Box<dyn eframe::App>)
    };
    eframe::run_native(&name, options, Box::new(create)).map_err(|e| anyhow!("{e}"))
}

impl eframe::App for PhoneApp {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let session = self.manager.state().session.clone();
        match session {
            Some(s) => self.screen.receive(ctx, &s),
            None if self.screen.texture.is_some() => self.screen.reset(),
            None => {}
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        for file in ctx.input(|i| i.raw.dropped_files.clone()) {
            self.manager.send(Command::SendFile(file.path().to_owned()));
        }
        let (session, notice, waiting) = {
            let s = self.manager.state();
            (s.session.clone(), s.notice.clone(), s.want_open)
        };
        if let Some(session) = session {
            bar(ui, |ui| {
                if bar_button(ui, "뒤로", "오른쪽 클릭 또는 Esc") {
                    session.press(key::BACK);
                }
                if bar_button(ui, "한/영", "맥의 한/영 전환을 따라갑니다. 폰만 바꾸려면 누르세요")
                {
                    language_key().into_iter().for_each(|c| session.send(c));
                }
            });
            self.screen.show(ui, &session, true);
        } else {
            let frame = Frame::new().fill(ui.visuals().panel_fill).inner_margin(24);
            CentralPanel::default().frame(frame).show(ui, |ui| {
                ui.label(RichText::new(&self.name).size(24.0).strong());
                ui.add_space(6.0);
                if waiting {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("폰에 연결하는 중");
                    });
                    ui.label(RichText::new("같은 Wi-Fi에서 무선 디버깅을 켜면 자동으로 열립니다.").color(MUTED));
                } else {
                    ui.label("먼저 Galaxy Mirror에서 폰을 연결한 다음 이 앱을 다시 열어 주세요.");
                }
            });
        }
        if let Some(n) = notice {
            show_notice(&ctx, &n);
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        stop(&self.manager);
    }
}

fn bar(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let frame = Frame::new().fill(ui.visuals().panel_fill).inner_margin(Margin::symmetric(6, 0));
    Panel::bottom("bar").exact_size(BAR).frame(frame).show_separator_line(false).show(ui, |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            content(ui);
        });
    });
}

fn bar_button(ui: &mut Ui, text: &str, tip: &str) -> bool {
    ui.add(Button::new(text).frame_when_inactive(false)).on_hover_text(tip).clicked()
}

impl eframe::App for App {
    /// 창이 숨겨져 있어도 호출된다.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(action) = self.actions.try_recv() {
            match action {
                Action::Open => {
                    self.manager.send(Command::Open(None));
                    self.show_window(ctx);
                }
                Action::Settings => {
                    self.draft = Some(self.manager.state().config.clone());
                    self.show_window(ctx);
                }
                Action::Quit => {
                    self.quitting = true;
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if !self.hidden && !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
            // 닫으면 메뉴 막대에 남는다. 종료는 메뉴에서.
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
            self.manager.send(Command::Close);
        }
        let session = self.manager.state().session.clone();
        match session {
            Some(s) => self.screen.receive(ctx, &s),
            None if self.screen.texture.is_some() => {
                self.screen.reset();
                self.picker = None;
                self.display_off = false;
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(START_SIZE));
            }
            None => {}
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        for file in ctx.input(|i| i.raw.dropped_files.clone()) {
            self.manager.send(Command::SendFile(file.path().to_owned()));
        }
        let (session, notice) = {
            let s = self.manager.state();
            (s.session.clone(), s.notice.clone())
        };
        match session {
            Some(s) => self.mirror(ui, &s),
            None => self.connect_screen(ui),
        }
        self.settings(&ctx);
        self.app_picker(&ctx);
        self.show_busy(&ctx);
        if let Some(n) = notice {
            show_notice(&ctx, &n);
        }
        if self.screenshot.is_some() && ctx.input(|i| i.time) > 8.0 {
            let path = self.screenshot.take().unwrap();
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                let _ = crate::check::save_png(&image, &path);
                std::process::exit(0);
            })));
        }
        if self.screenshot.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        stop(&self.manager);
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(22.0);
    ui.label(RichText::new(text).size(16.0).strong());
    ui.add_space(4.0);
}

fn show_notice(ctx: &egui::Context, n: &Notice) {
    let Some(left) = NOTICE_TIME.checked_sub(n.at.elapsed()) else { return };
    let fill = if n.error { Color32::from_rgb(120, 34, 34) } else { Color32::from_gray(50) };
    toast(ctx, &n.text, fill);
    ctx.request_repaint_after(left);
}

fn toast(ctx: &egui::Context, text: &str, fill: Color32) {
    egui::Area::new(Id::unique("notice"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -BAR - 10.0])
        .interactable(false)
        .show(ctx, |ui| {
            Frame::new().fill(fill).corner_radius(8).inner_margin(12).show(ui, |ui| {
                ui.set_max_width((ctx.content_rect().width() - 60.0).max(120.0));
                ui.label(RichText::new(text).color(Color32::WHITE));
            });
        });
}

fn style(ctx: &egui::Context) {
    if let Ok(bytes) = std::fs::read("/System/Library/Fonts/AppleSDGothicNeo.ttc") {
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("ko".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ko".into());
        fonts.families.entry(FontFamily::Monospace).or_default().push("ko".into());
        ctx.set_fonts(fonts);
    }
    ctx.all_styles_mut(|s| {
        for f in s.text_styles.values_mut() {
            f.size += 1.5;
        }
        s.spacing.button_padding = vec2(10.0, 6.0);
        s.spacing.item_spacing = vec2(8.0, 7.0);
        s.visuals.selection.bg_fill = ACCENT;
        s.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    });
}

fn tray(ctx: &egui::Context, tx: mpsc::Sender<Action>) -> Result<Tray> {
    let menu = Menu::new();
    menu.append_items(&[
        &MenuItem::with_id("open", "폰 화면 열기  ⌃⌥⌘G", true, None),
        &MenuItem::with_id("settings", "설정…", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", "Galaxy Mirror 종료", true, None),
    ])?;
    let (c, t) = (ctx.clone(), tx.clone());
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        let _ = t.send(match e.id.0.as_str() {
            "open" => Action::Open,
            "settings" => Action::Settings,
            "quit" => Action::Quit,
            _ => return,
        });
        c.request_repaint();
    })));
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Galaxy Mirror")
        .with_icon_templated(phone_icon()?)
        .build()
        .context("메뉴 막대 아이콘을 만들지 못했습니다")?;

    // 다른 앱이 단축키를 쓰고 있으면 메뉴로만 연다.
    let hotkeys = GlobalHotKeyManager::new().ok().filter(|m| {
        let mods = Modifiers::CONTROL | Modifiers::ALT | Modifiers::META;
        m.register(HotKey::new(Some(mods), Code::KeyG)).is_ok()
    });
    let c = ctx.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.state() == HotKeyState::Pressed {
            let _ = tx.send(Action::Open);
            c.request_repaint();
        }
    }));
    Ok(Tray { _icon: icon, _hotkeys: hotkeys })
}

/// 36px 폰 윤곽선. 템플릿 이미지라 알파만 쓰인다.
fn phone_icon() -> Result<Icon> {
    const N: i32 = 36;
    let mut px = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let outer = (9..27).contains(&x) && (3..33).contains(&y);
            let inner = (12..24).contains(&x) && (6..27).contains(&y);
            let corner = (x == 9 || x == 26) && (y == 3 || y == 32);
            px.extend([0, 0, 0, if outer && !inner && !corner { 255 } else { 0 }]);
        }
    }
    Ok(Icon::from_rgba(px, N as u32, N as u32)?)
}
