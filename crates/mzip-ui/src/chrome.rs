//! 主窗口的应用菜单、工具栏和导航，共用安装包内嵌的 mzip 与 Lucide 图标。
use super::*;
use document::Navigation;
use std::borrow::Cow;

pub struct Assets;
macro_rules! icons {
    ($($name:literal),*) => {
        const ASSETS:&[(&str,&[u8])]=&[
            ("download", include_bytes!("../assets/icons/download.svg")),
            ("copy",include_bytes!("../assets/icons/copy.svg")),
            ("lock", include_bytes!("../assets/icons/lock.svg")),
            ("mzip.png",include_bytes!("../../../installer/icons/m-48.png")),
            ("keyboard",include_bytes!("../assets/icons/settings-keyboard.svg")),
            ("info",include_bytes!("../assets/icons/settings-info.svg")),
            ("type",include_bytes!("../assets/icons/settings-type.svg")),
            ("palette",include_bytes!("../assets/icons/settings-palette.svg")),
            $(($name,include_bytes!(concat!("../assets/icons/lucide-",$name,".svg")))),*
        ];
    };
}
icons!(
    "folder-plus",
    "package-open",
    "zap",
    "trash",
    "circle-check-big",
    "toolbox",
    "settings",
    "moon",
    "chevron-left",
    "chevron-right",
    "arrow-up",
    "refresh-cw",
    "list",
    "layout-grid",
    "folder",
    "file-archive",
    "file",
    "search",
    "plus",
    "x",
    "minus",
    "maximize-2",
    "chevron-down",
    "chevron-up",
    "file-text",
    "file-image",
    "file-spreadsheet",
    "app-window",
    "house",
    "link",
    "monitor",
    "settings-2",
    "sliders-horizontal"
);
impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(key, _)| *key == path)
            .map(|(_, data)| Cow::Borrowed(*data)))
    }
    fn list(&self, prefix: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
pub fn glyph(name: &'static str, side: f32, color: Hsla) -> Svg {
    svg()
        .path(name)
        .size(unit(side))
        .flex_shrink_0()
        .text_color(color)
}
fn bar_field(c: Palette) -> Div {
    row()
        .min_w_0()
        .h(unit(28.))
        .gap(unit(7.))
        .px(unit(9.))
        .rounded_md()
        .border_1()
        .border_color(c.line)
        .bg(c.bg)
        .text_size(unit(13.))
}

#[derive(Clone, Copy)]
enum Action {
    Command(usize),
    Open,
    NewTab,
    CloseTab,
    Settings(usize),
    Search,
    Refresh,
    Invert,
    Clear,
    Grid(bool),
    Sort(usize),
    Sidebar,
    Toolbar,
    Logs,
}
use self::Action::{
    Clear, CloseTab, Command, Grid, Invert, Logs, NewTab, Open, Refresh, Search, Settings, Sidebar,
    Sort, Toolbar,
};
type MenuGroup = (&'static str, &'static [(&'static str, Action)]);
const MENUS: &[MenuGroup] = &[
    (
        "文件",
        &[
            ("打开压缩包…", Open),
            ("新建标签页", NewTab),
            ("添加文件…", Command(1)),
            ("添加文件夹…", Command(11)),
            ("新建文件夹", Command(10)),
            ("关闭标签页", CloseTab),
        ],
    ),
    (
        "编辑",
        &[
            ("全选", Command(9)),
            ("反选", Invert),
            ("清空勾选", Clear),
            ("重命名…", Command(4)),
            ("复制到压缩包…", Command(6)),
            ("移动到压缩包…", Command(7)),
            ("删除", Command(5)),
        ],
    ),
    ("查找", &[("查找文件", Search), ("搜索设置…", Settings(6))]),
    (
        "视图",
        &[
            ("列表", Grid(false)),
            ("网格", Grid(true)),
            ("显示或隐藏侧边栏", Sidebar),
            ("显示或隐藏工具栏", Toolbar),
            ("按名称排序", Sort(0)),
            ("按类型排序", Sort(4)),
            ("按大小排序", Sort(1)),
            ("按压缩大小排序", Sort(2)),
            ("按修改时间排序", Sort(3)),
            ("刷新", Refresh),
        ],
    ),
    (
        "工具",
        &[
            ("解压到…", Command(2)),
            ("智能解压", Command(13)),
            ("解压到同名目录", Command(12)),
            ("文件校验…", Command(14)),
            ("测试压缩包", Command(3)),
            ("打开所在文件夹", Command(8)),
            ("设置…", Settings(1)),
        ],
    ),
    (
        "帮助",
        &[
            ("键盘快捷键", Settings(8)),
            ("打开日志文件夹", Logs),
            ("关于 mzip", Settings(10)),
        ],
    ),
];
pub fn labels(group: usize) -> impl Iterator<Item = String> {
    MENUS[group].1.iter().map(|(label, _)| (*label).to_owned())
}
impl Mzip {
    pub fn menu_available(&self, group: usize, index: usize) -> bool {
        match MENUS[group].1[index].1 {
            Command(id) => self.available(id),
            _ => true,
        }
    }
    pub fn sort_by(&mut self, index: usize) {
        let tab = &mut self.tabs[self.active];
        tab.reverse = tab.sort == index && !tab.reverse;
        tab.sort = index;
        tab.anchor = None;
        tab.order();
    }
    pub fn menu_action(
        &mut self,
        group: usize,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match MENUS[group].1[index].1 {
            Command(id) => self.command(id, w, cx),
            Open => self.pick(cx),
            NewTab => self.open(home(self.p.home), true, cx),
            CloseTab => self.close_tab(self.active, cx),
            Settings(page) => self.show_settings(Some(page), w, cx),
            Search => self.search.focus_handle(cx).focus(w, cx),
            Refresh => self.open(self.tab().path.clone(), false, cx),
            Invert => {
                let tab = &mut self.tabs[self.active];
                tab.selected = tab
                    .rows
                    .iter()
                    .copied()
                    .filter(|i| !tab.selected.contains(i))
                    .collect();
                tab.anchor = None;
            }
            Clear => self.tabs[self.active].selected.clear(),
            Grid(grid) => {
                self.p.grid = grid;
                self.save();
            }
            Sort(column) => self.sort_by(column),
            Sidebar => {
                self.p.layout.hide_nav = !self.p.layout.hide_nav;
                self.save();
            }
            Toolbar => {
                self.p.layout.hide_tools = !self.p.layout.hide_tools;
                self.save();
            }
            Logs => {
                if let Err(e) =
                    mzip_platform::reveal_in_explorer(&mzip_platform::logging::logs_dir())
                {
                    self.message = Some(e);
                }
            }
        }
    }
    fn show_menu(&mut self, group: usize, w: &Window) {
        let mut pos = w.mouse_position();
        pos.y += unit(14.).to_pixels(w.rem_size());
        pos.x -= unit(20.).to_pixels(w.rem_size());
        self.popup = Some((Choice::Main(group), pos));
    }
    pub fn title_strip(&self, cx: &Context<Self>) -> Div {
        let c = self.c;
        let settings = self.settings.is_some();
        let drag = || {
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag)
        };
        row()
            .h(unit(43.))
            .flex_shrink_0()
            .pl(unit(12.))
            .border_b_1()
            .border_color(c.line)
            .child(img("mzip.png").size(unit(24.)).flex_shrink_0())
            .child(
                div()
                    .ml(unit(8.))
                    .mr(unit(if settings { 16. } else { 30. }))
                    .text_size(unit(17.))
                    .font_weight(FontWeight::BOLD)
                    .window_control_area(WindowControlArea::Drag)
                    .child("mzip"),
            )
            .when(settings, |d| {
                d.child(div().w(px(1.)).h(unit(18.)).bg(c.line).mr(unit(14.)))
                    .child(glyph("settings", 16., c.muted))
                    .child(
                        div()
                            .ml(unit(7.))
                            .text_size(unit(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("设置"),
                    )
                    .child(drag())
                    .child(
                        bar_field(c)
                            .mx(unit(14.))
                            .w(relative(0.36))
                            .max_w(unit(420.))
                            .bg(c.card)
                            .child(glyph("search", 14., c.muted))
                            .child(div().flex_1().min_w_0().child(self.lookup.clone())),
                    )
            })
            .when(!settings, |d| {
                d.children(MENUS.iter().enumerate().map(|(group, (label, _))| {
                    button(*label, c, cx, move |s, w, _| s.show_menu(group, w))
                        .w(unit(52.))
                        .text_color(c.muted)
                        .text_size(unit(13.))
                        .child(*label)
                }))
            })
            .child(drag())
            .when(settings, |d| {
                d.child(
                    button("return", c, cx, |s, w, cx| s.show_settings(None, w, cx))
                        .gap(unit(4.))
                        .child(glyph("chevron-left", 16., c.muted))
                        .text_size(unit(13.))
                        .child("返回"),
                )
            })
            .child(
                button("theme-toggle", c, cx, |s, _, _| {
                    s.p.theme = usize::from(!s.c.dark);
                    s.save();
                })
                .child(glyph("moon", 18., c.ink)),
            )
            .when(!settings, |d| {
                d.child(
                    button("settings", c, cx, |s, w, cx| {
                        s.show_settings(Some(1), w, cx);
                    })
                    .child(glyph("settings", 18., c.ink)),
                )
            })
            .child(div().w(unit(6.)))
            .when(cfg!(windows), |d| {
                d.children(
                    [
                        ("minus", WindowControlArea::Min),
                        ("maximize-2", WindowControlArea::Max),
                        ("x", WindowControlArea::Close),
                    ]
                    .into_iter()
                    .map(|(name, area)| {
                        row()
                            .id(name)
                            .w(unit(44.))
                            .h_full()
                            .justify_center()
                            .hover(move |d| {
                                d.bg(if area == WindowControlArea::Close {
                                    rgb(0xe05964).into()
                                } else {
                                    c.hover
                                })
                            })
                            .child(glyph(name, 17., c.ink))
                            .window_control_area(area)
                    }),
                )
            })
    }
    pub fn tools(&self, cx: &Context<Self>) -> Div {
        let c = self.c;
        let tab = self.tab();
        let quick = if tab.archive && !tab.selected.is_empty() {
            "解压勾选"
        } else {
            "一键解压"
        };
        row()
            .pl(unit(20.))
            .gap(unit(2.))
            .h(unit(76.))
            .flex_shrink_0()
            .bg(c.card)
            .border_b_1()
            .border_color(c.line)
            .children(
                [
                    (1, "folder-plus", "添加"),
                    (2, "package-open", "解压到"),
                    (12, "zap", quick),
                    (5, "trash", "删除"),
                    (3, "circle-check-big", "测试"),
                    (15, "toolbox", "工具"),
                ]
                .map(|(id, name, label)| {
                    let enabled = self.available(id);
                    button(format!("tool-{id}"), c, cx, move |s, w, cx| {
                        if enabled {
                            if id == 15 {
                                s.show_menu(4, w);
                            } else {
                                s.command(id, w, cx);
                            }
                        }
                    })
                    .flex_col()
                    .h(unit(66.))
                    .w(unit(78.))
                    .gap(unit(3.))
                    .px_0()
                    .text_size(unit(12.5))
                    .when(!enabled, |d| d.opacity(0.42).cursor_default())
                    .child(glyph(name, 29., c.muted))
                    .child(label)
                }),
            )
    }
    pub fn location_bar(&self, cx: &Context<Self>) -> Div {
        let c = self.c;
        let tab = self.tab();
        let sep = || div().h(unit(18.)).w(px(1.)).mx(unit(6.)).bg(c.line);
        let controls = row()
            .children(
                [
                    ("chevron-left", Navigation::Back),
                    ("chevron-right", Navigation::Forward),
                ]
                .map(|(name, nav)| {
                    button(name, c, cx, move |s, _, cx| s.history(nav, cx))
                        .w(unit(32.))
                        .px_0()
                        .child(glyph(name, 16., c.muted))
                        .when(tab.history.destination(nav).is_none(), |d| d.opacity(0.48))
                }),
            )
            .child(
                button("up", c, cx, |s, _, cx| s.go_up(cx))
                    .w(unit(32.))
                    .px_0()
                    .child(glyph("arrow-up", 16., c.muted)),
            )
            .child(sep())
            .child(
                button("reload", c, cx, |s, _, cx| {
                    s.open(s.tab().path.clone(), false, cx);
                })
                .child(glyph("refresh-cw", 16., c.muted)),
            )
            .child(sep())
            .children(
                [("list", false), ("layout-grid", true)].map(|(name, grid)| {
                    let active = self.p.grid == grid;
                    button(name, c, cx, move |s, _, _| {
                        s.p.grid = grid;
                        s.save();
                    })
                    .w(unit(29.))
                    .h(unit(28.))
                    .px_0()
                    .when(active, |d| d.bg(c.selection))
                    .child(glyph(
                        name,
                        15.,
                        if active { c.accent } else { c.muted },
                    ))
                }),
            );
        row()
            .h(unit(38.))
            .px(unit(12.))
            .gap(unit(16.))
            .bg(c.card)
            .text_size(unit(13.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(c.line)
            .child(controls)
            .child(
                bar_field(c)
                    .flex_1()
                    .child(glyph("folder", 15., rgb(0xf59e0b).into()))
                    .child(div().flex_1().min_w_0().child(self.address.clone()))
                    .child(
                        button("location-menu", c, cx, |s, w, _| {
                            s.popup = Some((Choice::Commands, w.mouse_position()));
                        })
                        .h(unit(24.))
                        .px_0()
                        .child(glyph("chevron-down", 14., c.muted)),
                    ),
            )
            .child(
                bar_field(c)
                    .w(unit(211.))
                    .child(glyph("search", 14., c.muted))
                    .child(div().flex_1().min_w_0().child(self.search.clone())),
            )
    }
}
