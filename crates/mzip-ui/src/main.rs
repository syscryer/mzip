#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(
    clippy::wildcard_imports,
    clippy::unreadable_literal,
    clippy::too_many_lines,
    clippy::struct_excessive_bools,
    clippy::cast_precision_loss,
    clippy::needless_pass_by_value
)]
mod actions;
mod app_menu;
mod browser;
mod chrome;
mod dispatch;
mod document;
#[cfg(unix)]
mod drag;
mod extraction;
mod input;
mod settings;
mod startup;
mod theme;

use actions::{Dialog, Job, Output};
use dispatch::{backend_for, format_bytes};
use document::{Tab, home};
use extraction::{Batch, Destination};
use gpui::{prelude::*, *};
use input::TextInput;
use mzip_format_zip::NameEncoding;
use mzip_platform::config;
use settings::Choice;
use startup::{StartupAction, parse_startup_args};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use theme::{Layout, Palette, Prefs};

fn unit(n: f32) -> Rems {
    rems(n / 16.)
}
fn row() -> Div {
    div().flex().flex_row().items_center()
}
fn col() -> Div {
    div().flex().flex_col()
}
#[cfg(not(windows))]
fn icon(code: &'static str) -> Div {
    let symbol = match code {
        "\u{e73e}" => "✓",
        "\u{e70d}" => "⌄",
        "\u{e70e}" => "⌃",
        "\u{e8b7}" => "…",
        _ => "",
    };
    row().text_size(unit(14.)).child(symbol)
}
#[cfg(windows)]
fn icon(code: &'static str) -> Div {
    div()
        .font_family("Segoe MDL2 Assets")
        .text_size(unit(14.))
        .child(code)
}
fn field(input: &Entity<TextInput>, c: Palette) -> Div {
    row()
        .h(unit(34.))
        .min_w_0()
        .px(unit(10.))
        .bg(c.card)
        .rounded_md()
        .border_1()
        .border_color(c.line)
        .child(input.clone())
}
fn set(input: &Entity<TextInput>, text: String, cx: &mut App) {
    input.update(cx, |i, cx| i.set(text, cx));
}
fn button(
    id: impl Into<SharedString>,
    c: Palette,
    cx: &Context<Mzip>,
    action: impl Fn(&mut Mzip, &mut Window, &mut Context<Mzip>) + 'static,
) -> Stateful<Div> {
    row()
        .id(id.into())
        .flex_shrink_0()
        .gap(unit(7.))
        .h(unit(32.))
        .px(unit(10.))
        .rounded_md()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(c.hover))
        .on_click(cx.listener(move |this, _, w, cx| {
            cx.stop_propagation();
            action(this, w, cx);
            cx.notify();
        }))
}
#[cfg(windows)]
fn native_handle(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(h) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(h) = h.as_raw()
    {
        return h.hwnd.get();
    }
    0
}
struct Mzip {
    p: Prefs,
    c: Palette,
    config: config::AppConfig,
    support: (bool, bool),
    applied: Option<(usize, bool)>,
    #[cfg(windows)]
    hwnd: isize,
    user: PathBuf,
    desktop: PathBuf,
    sidebar_dirs: [PathBuf; 3],
    focus: FocusHandle,
    search: Entity<TextInput>,
    lookup: Entity<TextInput>,
    address: Entity<TextInput>,
    settings: Option<usize>,
    editing: bool,
    popup: Option<(Choice, Point<Pixels>)>,
    fonts: Vec<String>,
    scroll: ScrollHandle,
    tabs: Vec<Tab>,
    active: usize,
    list: UniformListScrollHandle,
    dialog: Option<Dialog>,
    message: Option<String>,
    task: Option<Job>,
    navigation: Option<Task<()>>,
    rx: mpsc::Receiver<Output>,
    tx: mpsc::Sender<Output>,
    temps: Vec<tempfile::TempDir>,
    #[cfg(unix)]
    pending_files: std::collections::VecDeque<PathBuf>,
    #[cfg(unix)]
    drag_files: Option<drag::Prepared>,
    drag: Option<usize>,
    polling: bool,
    deferred_show: bool,
}
impl Mzip {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        args: Result<startup::StartupOptions, String>,
        deferred_show: bool,
    ) -> Self {
        let mut config = config::load();
        if let Ok(enabled) = mzip_platform::current().context_menu_registered() {
            config.context_menu_enabled = enabled;
        }
        #[cfg(unix)]
        if let Ok(extensions) = mzip_platform::unix::registered_extensions() {
            config.associations = extensions;
        }
        let mut p = Prefs::load(config.dark);
        if args.as_ref().is_ok_and(|args| args.dark) {
            p.theme = 1;
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let search = TextInput::new("搜索当前目录", false, cx);
        cx.observe(&search, |this, search, cx| {
            let q = search.read(cx).text();
            if q != this.tab().query {
                this.filter(q);
                cx.notify();
            }
        })
        .detach();
        let lookup = TextInput::new("查找设置", false, cx);
        cx.observe(&lookup, |this, _, cx| {
            this.scroll.set_offset(Point::default());
            cx.notify();
        })
        .detach();
        let (tx, rx) = mpsc::channel();
        let user = home(1);
        let mut app = Self {
            p,
            c: Palette::default(),
            config,
            support: mzip_platform::window::backdrop_support(),
            applied: None,
            #[cfg(windows)]
            hwnd: native_handle(window),
            sidebar_dirs: mzip_platform::desktop::sidebar_dirs(&user),
            user,
            desktop: home(0),
            focus,
            search,
            lookup,
            address: TextInput::new("输入路径后按 Enter", false, cx),
            settings: None,
            editing: false,
            popup: None,
            fonts: Vec::new(),
            scroll: ScrollHandle::new(),
            tabs: vec![Tab::default()],
            active: 0,
            list: UniformListScrollHandle::new(),
            dialog: None,
            message: None,
            task: None,
            navigation: None,
            rx,
            tx,
            temps: Vec::new(),
            #[cfg(unix)]
            pending_files: Default::default(),
            #[cfg(unix)]
            drag_files: None,
            drag: None,
            polling: false,
            deferred_show,
        };
        cx.observe_window_appearance(window, |s, _, cx| {
            s.support = mzip_platform::window::backdrop_support();
            s.applied = None;
            cx.notify();
        })
        .detach();
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            view.update(cx, |s, cx| {
                if s.task.is_some() {
                    s.message = Some("请等任务结束或取消任务后再关闭窗口".into());
                    cx.notify();
                    false
                } else {
                    true
                }
            })
            .unwrap_or(true)
        });
        match args {
            Ok(a) => app.start(a.action, cx),
            Err(e) => app.message = Some(e),
        }
        app
    }
    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    fn filter(&mut self, q: String) {
        self.tabs[self.active].filter(q, &self.p);
        self.list.scroll_to_item(0, ScrollStrategy::Top);
    }
    fn save(&mut self) {
        if let Err(e) = self.p.save() {
            self.message = Some(e);
        }
    }
    fn show_settings(&mut self, page: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        self.settings = page;
        self.popup = None;
        self.editing = false;
        self.focus.focus(w, cx);
        set(&self.lookup, String::new(), cx);
        self.scroll.set_offset(Point::default());
        if page.is_none() && self.tab().path.as_os_str().is_empty() && self.task.is_none() {
            self.open(home(self.p.home), false, cx);
        }
    }
}
impl Render for Mzip {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.polling && (self.task.is_some() || self.drag.is_some()) {
            self.polling = true;
            cx.spawn(async move |weak, cx| {
                let mut interval = 16;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(interval))
                        .await;
                    if !weak
                        .update_in(cx, |s, window, cx| {
                            s.pump(cx);
                            s.show_if_needed(window);
                            interval = (interval * 2).min(60);
                            s.polling = s.task.is_some() || s.drag.is_some();
                            s.polling
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(unix)]
        if self.task.is_none()
            && self.navigation.is_none()
            && self.dialog.is_none()
            && self.message.is_none()
            && let Some(path) = self.pending_files.pop_front()
        {
            self.open(path, true, cx);
        }
        self.show_if_needed(w);
        if let Some(dialog) = &mut self.dialog {
            dialog.focus_once(w, cx);
        } else if w.focused(cx).is_none() {
            self.focus.focus(w, cx);
        }
        let c = self.p.palette(w.appearance(), self.support);
        self.c = c;
        if self.applied != Some((self.p.material, c.dark)) {
            w.set_background_appearance(WindowBackgroundAppearance::Opaque);
            #[cfg(windows)]
            mzip_platform::window::prepare_backdrop(self.hwnd, c.dark);
            w.set_background_appearance(self.p.backdrop(self.support));
            self.applied = Some((self.p.material, c.dark));
        }
        w.set_rem_size(px(16. * theme::SCALES[self.p.zoom]));
        let font = if cfg!(windows) && self.p.font.is_empty() {
            "Microsoft YaHei UI".to_owned()
        } else {
            self.p.font.clone()
        };
        let body = if let Some(page) = self.settings {
            self.preferences(page, cx)
        } else {
            self.browser(w, cx)
        };
        col()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .when(!font.is_empty(), |d| d.font_family(font))
            .text_size(unit(14.))
            .line_height(unit(21.))
            .text_color(c.ink)
            .bg(c.chrome)
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| {
                s.dropped(paths.paths().to_vec(), cx);
            }))
            .child(self.title_strip(cx))
            .child(body)
            .when(self.task.is_some(), |d| d.child(self.task_overlay(cx)))
            .when(self.dialog.is_some(), |d| d.child(self.form(cx)))
            .when_some(self.popup, |d, (choice, pos)| {
                d.child(self.menu(choice, pos, cx))
            })
            .when_some(self.message.clone(), |d, msg| d.child(self.alert(msg, cx)))
    }
}
fn main() {
    mzip_platform::logging::init(env!("CARGO_PKG_VERSION"));
    mzip_platform::logging::install_panic_hook();
    let app = gpui_platform::application().with_assets(chrome::Assets);
    // Finder can deliver the first open event before the window is created.
    #[cfg(unix)]
    let (send, receive) = async_channel::unbounded();
    #[cfg(unix)]
    app.on_open_urls(move |urls| {
        for path in urls.iter().filter_map(|u| startup::local_file_url(u)) {
            let _ = send.try_send(path);
        }
    });
    app.run(move |cx: &mut App| {
        input::bind(cx);
        let mut initial = size(px(1160.), px(880.));
        if let Some(display) = cx.primary_display() {
            let screen = display.bounds().size;
            initial.width = initial.width.min(screen.width - px(40.));
            initial.height = initial.height.min(screen.height - px(70.));
        }
        let bounds = Bounds::centered(None, initial, cx);
        let args = parse_startup_args(&std::env::args_os().skip(1).collect::<Vec<_>>());
        // 直接解压时只在慢任务、询问密码或提示结果时显示窗口。
        let deferred_show = cfg!(windows)
            && matches!(
                args.as_ref().map(|a| &a.action),
                Ok(StartupAction::Extract {
                    mode: Destination::Here | Destination::Named | Destination::Smart,
                    ..
                })
            );
        let options = WindowOptions {
            #[cfg(target_os = "linux")]
            app_id: Some("mzip".into()),
            show: !deferred_show,
            focus: !deferred_show,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(820.), px(570.))),
            titlebar: Some(TitlebarOptions {
                title: Some("mzip".into()),
                appears_transparent: cfg!(windows),
                ..Default::default()
            }),
            ..Default::default()
        };
        let main_window = match cx.open_window(options, |window, cx| {
            cx.new(|cx| Mzip::new(window, cx, args, deferred_show))
        }) {
            Ok(window) => window,
            Err(e) => {
                eprintln!("mzip · {e}");
                cx.quit();
                return;
            }
        };
        #[cfg(unix)]
        cx.spawn(async move |cx| {
            while let Ok(file) = receive.recv().await {
                if main_window
                    .update(cx, |s, w, cx| {
                        s.settings = None;
                        s.popup = None;
                        s.pending_files.push_back(file);
                        w.activate_window();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        if cfg!(target_os = "macos") {
            app_menu::install(main_window, cx);
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if !deferred_show {
            cx.activate(true);
        }
    });
}

impl Mzip {
    fn show_if_needed(&mut self, w: &Window) {
        if self.deferred_show
            && (self.message.is_some()
                || self.dialog.is_some()
                || self.task.as_ref().is_some_and(|j| j.visible))
        {
            self.deferred_show = false;
            w.activate_window();
        }
    }
}
