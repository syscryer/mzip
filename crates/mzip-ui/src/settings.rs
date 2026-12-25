use super::*;
use chrome::glyph;
use mzip_platform::{FileAssociation, current};

const PAGES: [(&str, &str, &str); 11] = [
    ("settings-2", "常规", "启动 主页"),
    (
        "palette",
        "外观",
        "主题 颜色 深色 浅色 背景 质感 mica alt 亚克力 纯色 色调 图片 字体 界面缩放 列表密度 布局 强调色",
    ),
    ("folder", "浏览", "网格 列表 隐藏"),
    ("app-window", "标签页与窗口", "打开 新标签"),
    ("house", "侧边栏与主页", "布局 工具栏 状态栏"),
    (
        "file-archive",
        "文件操作",
        "覆盖 解压 冲突 临时目录 空文件夹 乱码 ZIP 文件名 编码 密码 静默",
    ),
    ("search", "搜索", "大小写 路径"),
    (
        "list",
        "右键菜单",
        "Finder Dolphin Nautilus Nemo 资源管理器 智能解压 批量 文件校验 排序 隐藏",
    ),
    ("keyboard", "键盘快捷键", "ctrl cmd command ⌘"),
    (
        "link",
        "集成",
        "默认应用 文件关联 zip 7z rar iso udf tar gz bz2 xz zst zstd tzst lz4",
    ),
    ("info", "关于与更新", "版本 mzip gpui"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Choice {
    Night,
    Material,
    Tint,
    Picture,
    Font,
    Zoom,
    Density,
    Home,
    Overwrite,
    Encoding,
    BatchMode,
    Temp,
    Level,
    Format,
    Commands,
    Main(usize),
}
const REVEAL: &str = if cfg!(target_os = "macos") {
    "在 Finder 中显示"
} else if cfg!(windows) {
    "在资源管理器中显示"
} else {
    "在文件管理器中显示"
};
impl Choice {
    fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Night => &["深色", "深蓝", "纯黑"],
            Self::Material => &["Mica", "Mica Alt", "亚克力（半透明）", "纯色"],
            Self::Tint => &["默认", "暖色", "冷色", "薄荷", "强调色"],
            Self::Picture => &["无", "选择图片…"],
            Self::Zoom => &["85%", "90%", "100%", "110%", "125%", "150%"],
            Self::Density => &["紧凑", "标准", "宽松"],
            Self::Home => &["桌面", "用户目录"],
            Self::BatchMode => &["分别建目录", "合并到目标目录"],
            Self::Encoding => &[
                "自动识别",
                "UTF-8",
                "简体中文 GB18030",
                "日文 Shift_JIS",
                "西欧 CP437",
            ],
            Self::Overwrite => &["自动重命名", "跳过", "覆盖"],
            Self::Temp => &["系统临时目录", "压缩包所在目录", "自定义目录…"],
            Self::Level => &["仅存储", "快速", "标准", "最大"],
            Self::Format => &[
                "ZIP",
                "7z",
                "TAR",
                "TAR.GZ",
                "TAR.BZ2",
                "TAR.XZ",
                "TAR.ZST",
                "TAR.LZ4",
                "Zstandard (.zst)",
                "LZ4",
                "Gzip",
                "Bzip2",
                "XZ",
            ],
            Self::Main(_) => &[],
            Self::Commands => &[
                "打开",
                "压缩",
                "解压到…",
                "测试",
                "重命名",
                "删除",
                "复制到压缩包…",
                "移动到压缩包…",
                REVEAL,
                "全选",
                "新建文件夹",
                "添加文件夹…",
                "解压到同名目录",
                "智能解压",
                "文件校验…",
            ],
            Self::Font => &["默认"],
        }
    }
}
// 用缩略工具栏和文件行预览主窗口。两种主题尺寸一致，跟随系统时各显示一半。
fn tiny_window(palette: Palette) -> Div {
    let Palette {
        bg,
        card,
        muted,
        accent,
        ..
    } = palette;
    let line = move |width| {
        div()
            .w(unit(width))
            .h(unit(2.5))
            .rounded_full()
            .bg(muted.opacity(0.56))
    };
    col()
        .w(unit(116.))
        .h(unit(72.))
        .rounded_t_md()
        .bg(bg)
        .p(unit(5.))
        .gap(unit(4.))
        .child(
            row()
                .gap(unit(4.))
                .child(div().size(unit(6.)).bg(rgb(0x7953e8)).rounded(unit(1.5)))
                .child(line(13.))
                .child(div().flex_1())
                .child(line(4.))
                .child(line(4.))
                .child(line(4.)),
        )
        .child(
            row()
                .bg(card)
                .rounded_sm()
                .px(unit(5.))
                .h(unit(15.))
                .justify_between()
                .children(
                    [
                        "folder-plus",
                        "package-open",
                        "zap",
                        "trash",
                        "circle-check-big",
                        "toolbox",
                    ]
                    .map(|name| glyph(name, 8., muted)),
                ),
        )
        .child(
            col()
                .bg(card)
                .rounded_sm()
                .p(unit(3.))
                .gap(unit(1.))
                .children([29., 41., 23.].into_iter().enumerate().map(|(i, width)| {
                    row()
                        .h(unit(8.))
                        .px(unit(3.))
                        .gap(unit(4.))
                        .when(i == 1, |d| d.bg(accent.opacity(0.20)).rounded_sm())
                        .child(glyph(
                            if i == 0 { "folder" } else { "file" },
                            6.,
                            if i == 0 { rgb(0xf59e0b).into() } else { muted },
                        ))
                        .child(line(width))
                        .child(div().flex_1())
                        .child(line(14.))
                })),
        )
}
impl Mzip {
    fn index_of(&self, ch: Choice) -> usize {
        let p = &self.p;
        match ch {
            Choice::Night => p.night,
            Choice::Material => p.material,
            Choice::Tint => p.tint,
            Choice::Picture => usize::from(p.picture.is_some()),
            Choice::Font => self
                .fonts
                .iter()
                .position(|f| *f == p.font)
                .map_or(0, |i| i + 1),
            Choice::Zoom => p.zoom,
            Choice::Density => p.density,
            Choice::Home => p.home,
            Choice::BatchMode => usize::from(self.dialog.as_ref().is_some_and(Dialog::merged)),
            Choice::Encoding => p.zip_encoding,
            Choice::Overwrite => self.dialog.as_ref().map_or(p.overwrite, |d| d.overwrite),
            Choice::Temp => match self.config.extract_temp_mode.as_str() {
                "current" => 1,
                "custom" => 2,
                _ => 0,
            },
            Choice::Level => self.dialog.as_ref().map_or(2, |d| d.level),
            Choice::Format => self.dialog.as_ref().map_or(0, |d| d.format),
            Choice::Commands | Choice::Main(_) => usize::MAX,
        }
    }
    pub fn select(&self, ch: Choice, cx: &Context<Self>) -> Stateful<Div> {
        let c = self.c;
        let text = match ch {
            Choice::Font if !self.p.font.is_empty() => self.p.font.clone(),
            Choice::Picture => self
                .p
                .picture
                .as_ref()
                .and_then(|p| p.file_name())
                .map_or_else(|| "无".into(), |n| n.to_string_lossy().to_string()),
            _ => ch.labels()[self.index_of(ch)].to_owned(),
        };
        row()
            .id(SharedString::from(format!("select-{ch:?}")))
            .w(unit(152.))
            .h(unit(30.))
            .px(unit(10.))
            .text_size(unit(13.))
            .rounded_md()
            .bg(c.bg)
            .border_1()
            .border_color(c.line)
            .cursor_pointer()
            .hover(move |s| s.border_color(c.accent))
            .child(div().flex_1().truncate().child(text))
            .child(glyph("chevron-down", 14., c.muted))
            .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                if ch == Choice::Font && s.fonts.is_empty() {
                    s.fonts = w.text_system().all_font_names();
                    s.fonts.sort_unstable();
                    s.fonts.dedup();
                }
                let mut pos = e.position();
                pos.x -= px(60.);
                pos.y += px(12.);
                s.popup = Some((ch, pos));
                cx.notify();
                cx.stop_propagation();
            }))
    }
    pub fn menu(&self, ch: Choice, pos: Point<Pixels>, cx: &Context<Self>) -> Div {
        let c = self.c;
        let index = self.index_of(ch);
        let main = if let Choice::Main(group) = ch {
            Some(group)
        } else {
            None
        };
        let labels = ch
            .labels()
            .iter()
            .map(ToString::to_string)
            .chain(main.into_iter().flat_map(chrome::labels))
            .chain(self.fonts.iter().filter(|_| ch == Choice::Font).cloned());
        let items = col()
            .id("choices")
            .overflow_y_scroll()
            .max_h(unit(335.))
            .w(unit(if ch == Choice::Font { 278. } else { 191. }))
            .p(unit(5.))
            .bg(c.card)
            .border_1()
            .border_color(c.line)
            .shadow_lg()
            .rounded_xl()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(
                labels
                    .enumerate()
                    .filter(|(i, _)| match ch {
                        Choice::Format => {
                            self.dialog.as_ref().is_some_and(|d| d.format_available(*i))
                        }
                        Choice::Commands => self.available(*i),
                        Choice::Main(g) => self.menu_available(g, *i),
                        _ => true,
                    })
                    .map(|(i, label)| {
                        button(format!("item{i}"), c, cx, move |s, w, cx| {
                            s.popup = None;
                            s.choose(ch, i, w, cx);
                        })
                        .justify_start()
                        .child(
                            icon(if i == index { "\u{e73e}" } else { "" })
                                .w(unit(16.))
                                .text_color(c.accent)
                                .text_size(unit(12.)),
                        )
                        .child(div().truncate().child(
                            if ch == Choice::Commands && i == 1 && self.tab().archive {
                                "添加文件…".to_owned()
                            } else {
                                label
                            },
                        ))
                        .when(i == index, |d| d.font_weight(FontWeight::SEMIBOLD))
                    }),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    s.popup = None;
                    cx.notify();
                }),
            )
            .child(anchored().position(pos).snap_to_window().child(items))
    }
    fn choose(&mut self, ch: Choice, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        match ch {
            Choice::Night => self.p.night = i,
            Choice::Material => self.p.material = i,
            Choice::Tint => self.p.tint = i,
            Choice::Picture => {
                if i == 0 {
                    self.p.picture = None;
                } else if let Some(path) = rfd::FileDialog::new()
                    .add_filter("背景图片", &["jpg", "jpeg", "png", "bmp", "webp"])
                    .pick_file()
                {
                    self.p.picture = Some(path);
                }
            }
            Choice::Font => {
                self.p.font = if i == 0 {
                    String::new()
                } else {
                    self.fonts[i - 1].clone()
                }
            }
            Choice::Zoom => self.p.zoom = i,
            Choice::Density => self.p.density = i,
            Choice::Home => self.p.home = i,
            Choice::BatchMode => {
                if let Some(d) = &mut self.dialog {
                    d.set_merged(i == 1);
                }
                return;
            }
            Choice::Encoding => {
                self.p.zip_encoding = i;
                if self.tab().archive
                    && mzip_core::ArchiveFormat::detect(&self.tab().path)
                        == Some(mzip_core::ArchiveFormat::Zip)
                {
                    self.open(self.tab().path.clone(), false, cx);
                }
            }
            Choice::Overwrite => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.overwrite = i;
                    return;
                }
                self.p.overwrite = i;
            }
            Choice::Temp => {
                if i == 2 {
                    let Some(path) = rfd::FileDialog::new().pick_folder() else {
                        return;
                    };
                    self.config.extract_temp_path = path.to_string_lossy().into_owned();
                }
                ["system", "current", "custom"][i].clone_into(&mut self.config.extract_temp_mode);
                self.save_config();
                return;
            }
            Choice::Level => {
                if let Some(d) = &mut self.dialog {
                    d.level = i;
                }
                return;
            }
            Choice::Format => {
                if let Some(d) = &mut self.dialog {
                    d.format = i;
                    d.set_extension(cx);
                }
                return;
            }
            Choice::Main(group) => {
                self.menu_action(group, i, w, cx);
                return;
            }
            Choice::Commands => {
                self.command(i, w, cx);
                return;
            }
        }
        self.save();
    }
    fn save_config(&mut self) {
        if let Err(e) = config::save(&self.config) {
            self.message = Some(e);
        }
    }
    const ROW_PADDING: f32 = 16.;
    const ICON_SIZE: f32 = 17.;
    const ROW_GAP: f32 = 11.;

    fn group(&self, title: &'static str, content: Div) -> Div {
        col()
            .gap(unit(8.))
            .flex_shrink_0()
            .child(
                div()
                    .text_color(self.c.ink)
                    .text_size(unit(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .pl(unit(2.))
                    .child(title),
            )
            .child(
                content
                    .bg(self.c.card)
                    .rounded_lg()
                    .border_1()
                    .border_color(self.c.line)
                    .overflow_hidden(),
            )
    }
    pub fn setting(
        &self,
        symbol: &'static str,
        title: &str,
        detail: &str,
        value: impl IntoElement,
    ) -> Div {
        let c = self.c;
        row()
            .min_h(unit(46.))
            .px(unit(Self::ROW_PADDING))
            .py(unit(7.))
            .gap(unit(Self::ROW_GAP))
            .flex_shrink_0()
            .child(
                div()
                    .w(unit(Self::ICON_SIZE))
                    .flex_shrink_0()
                    .when(!symbol.is_empty(), |d| {
                        d.child(glyph(symbol, Self::ICON_SIZE, c.muted))
                    }),
            )
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(title.to_owned())
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(unit(12.))
                                .line_height(unit(18.))
                                .text_color(c.muted)
                                .truncate()
                                .child(detail.to_owned()),
                        )
                    }),
            )
            .child(value)
    }
    fn appearance(&self, cx: &Context<Self>) -> Div {
        // 与设置行的标题对齐，预留左内边距、图标和间距。
        let label_inset = unit(Self::ROW_PADDING + Self::ICON_SIZE + Self::ROW_GAP);
        let c = self.c;
        let p = &self.p;
        let previews = [
            p.palette_for(false, self.support),
            p.palette_for(true, self.support),
        ];
        let cards =
            row()
                .flex_wrap()
                .pl(label_inset)
                .pb(unit(14.))
                .gap(unit(9.))
                .children(["浅色", "深色", "跟随系统"].into_iter().enumerate().map(
                    |(i, title)| {
                        let active = p.theme == i;
                        let preview = if i == 2 {
                            row()
                                .child(
                                    div()
                                        .w(unit(58.))
                                        .overflow_hidden()
                                        .child(tiny_window(previews[0])),
                                )
                                .child(
                                    div()
                                        .w(unit(58.))
                                        .overflow_hidden()
                                        .child(tiny_window(previews[1]).ml(unit(-58.))),
                                )
                        } else {
                            tiny_window(previews[i])
                        };
                        col()
                            .id(title)
                            .rounded_lg()
                            .border_2()
                            .border_color(if active { c.accent } else { c.line })
                            .overflow_hidden()
                            .cursor_pointer()
                            .hover(move |s| s.border_color(c.accent))
                            .child(preview)
                            .child(
                                row()
                                    .h(unit(26.))
                                    .justify_center()
                                    .text_size(unit(12.5))
                                    .when(active, |d| d.font_weight(FontWeight::BOLD))
                                    .child(title),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.p.theme = i;
                                s.save();
                                cx.notify();
                            }))
                    },
                ));
        let colors = row()
            .pl(label_inset)
            .pb(unit(12.))
            .gap(unit(9.))
            .flex_wrap()
            .children((0..12).map(|i| {
                let swatch = div()
                    .size(unit(22.))
                    .rounded_full()
                    .bg(rgb(p.color(i)))
                    .overflow_hidden()
                    .when(i >= 10, |d| {
                        d.bg(linear_gradient(
                            135.,
                            linear_color_stop(
                                rgb(if i == 10 { 0x1171be } else { 0xc34927 }),
                                if i == 10 { 0.49 } else { 0. },
                            ),
                            linear_color_stop(
                                rgb(if i == 10 { 0x99c6e8 } else { 0x5269ce }),
                                if i == 10 { 0.51 } else { 1. },
                            ),
                        ))
                    });
                row()
                    .id(("accent", i))
                    .size(unit(30.))
                    .rounded_full()
                    .justify_center()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if i == p.accent {
                        c.ink
                    } else {
                        transparent_black()
                    })
                    .hover(move |s| s.border_color(c.muted))
                    .child(swatch)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if i == 11 {
                            s.custom_color(cx);
                        } else {
                            s.p.accent = i;
                            s.save();
                        }
                        cx.notify();
                    }))
            }));
        let hint =
            if p.material != 3 && p.backdrop(self.support) == WindowBackgroundAppearance::Opaque {
                "系统未启用该材质，当前使用纯色"
            } else {
                "侧边栏和顶栏"
            };
        let themes = col()
            .child(self.setting("moon", "主题", "", div()))
            .child(cards)
            .child(self.setting(
                "",
                "深色样式",
                "选择深色或跟随系统时应用",
                self.select(Choice::Night, cx),
            ))
            .child(self.rule())
            .child(
                self.setting(
                    "palette",
                    "强调色",
                    "选中项、焦点和按钮",
                    div()
                        .text_color(c.muted)
                        .text_size(unit(12.))
                        .child(theme::NAMES[p.accent]),
                ),
            )
            .child(colors)
            .child(self.rule())
            .when(cfg!(windows), |d| {
                d.child(self.setting(
                    "monitor",
                    "背景质感",
                    hint,
                    self.select(Choice::Material, cx),
                ))
            })
            .child(self.setting("", "背景色调", "", self.select(Choice::Tint, cx)))
            .child(self.rule())
            .child(self.setting(
                "file-image",
                "背景图片",
                "显示在文件列表后面",
                self.select(Choice::Picture, cx),
            ));
        let fonts = col()
            .child(self.setting(
                "type",
                "字体",
                "mzip 压缩管理器  Aa 123",
                self.select(Choice::Font, cx),
            ))
            .child(self.rule())
            .child(self.setting(
                "sliders-horizontal",
                "界面缩放",
                "",
                self.select(Choice::Zoom, cx),
            ))
            .child(self.setting("", "列表密度", "", self.select(Choice::Density, cx)))
            .child(
                self.setting(
                    "",
                    "布局",
                    "",
                    row()
                        .gap_2()
                        .child(
                            button("edit", c, cx, |s, _, _| s.editing = !s.editing)
                                .border_1()
                                .border_color(c.line)
                                .child(if self.editing {
                                    "完成"
                                } else {
                                    "编辑布局"
                                }),
                        )
                        .child(
                            button("reset", c, cx, |s, _, _| {
                                s.p.layout = Layout::default();
                                s.save();
                            })
                            .border_1()
                            .border_color(c.line)
                            .when(p.layout == Layout::default(), |d| d.opacity(0.45))
                            .child("重置布局"),
                        ),
                ),
            )
            .when(self.editing, |d| d.child(self.layout_controls(cx)));
        col()
            .gap(unit(18.))
            .child(self.group("主题和颜色", themes))
            .child(self.group("字体与大小", fonts))
    }
    fn rule(&self) -> Div {
        div().h(px(1.)).bg(self.c.line)
    }
    fn toggle(
        &self,
        label: &str,
        on: bool,
        cx: &Context<Self>,
        action: impl Fn(&mut Self) + 'static,
    ) -> Div {
        let c = self.c;
        self.setting(
            "",
            label,
            "",
            button(label.to_owned(), c, cx, move |s, _, _| {
                action(s);
                s.save();
            })
            .child(if on { "开" } else { "关" })
            .child(
                row()
                    .w(unit(38.))
                    .h(unit(21.))
                    .px(unit(3.))
                    .rounded_full()
                    .bg(if on { c.accent } else { c.muted })
                    .when(on, gpui::Styled::justify_end)
                    .child(div().size(unit(15.)).rounded_full().bg(c.card)),
            ),
        )
    }
    fn layout_controls(&self, cx: &Context<Self>) -> Div {
        let l = self.p.layout;
        col()
            .child(self.toggle("显示侧边栏", !l.hide_nav, cx, |s| {
                s.p.layout.hide_nav = !s.p.layout.hide_nav;
            }))
            .child(self.toggle("显示工具栏", !l.hide_tools, cx, |s| {
                s.p.layout.hide_tools = !s.p.layout.hide_tools;
            }))
            .child(self.toggle("显示状态栏", !l.hide_status, cx, |s| {
                s.p.layout.hide_status = !s.p.layout.hide_status;
            }))
            .child(self.toggle("显示修改时间", !l.hide_date, cx, |s| {
                s.p.layout.hide_date = !s.p.layout.hide_date;
            }))
            .child(self.toggle("显示压缩后大小", !l.hide_packed, cx, |s| {
                s.p.layout.hide_packed = !s.p.layout.hide_packed;
            }))
    }
    fn shell(&mut self, extension: Option<String>, enable: bool) {
        let result = if let Some(ext) = extension {
            if enable {
                FileAssociation::from_extension(&ext, false)
                    .and_then(|a| current().register_file_associations(&[a], false, false))
                    .map(|_| {
                        if !self.config.associations.contains(&ext) {
                            self.config.associations.push(ext);
                        }
                    })
            } else {
                current()
                    .unregister_file_associations(std::slice::from_ref(&ext), false, false)
                    .map(|_| self.config.associations.retain(|v| v != &ext))
            }
        } else {
            if enable {
                current().register_context_menu(
                    &mzip_platform::ContextMenuOptions {
                        actions: self.config.visible_actions(),
                        sync_visibility: true,
                        ..mzip_platform::ContextMenuOptions::default()
                    },
                    false,
                )
            } else {
                current().unregister_context_menu(false, false)
            }
            .map(|_| self.config.context_menu_enabled = enable)
        };
        match result {
            Ok(()) => self.save_config(),
            Err(e) => self.message = Some(e.to_string()),
        }
    }
    fn menu_settings(&self, cx: &Context<Self>) -> Div {
        let mut controls = col()
            .child(self.toggle(
                if cfg!(windows) {
                    "启用经典右键菜单"
                } else if cfg!(target_os = "macos") {
                    "启用 Finder 快速操作"
                } else {
                    "启用文件管理器菜单"
                },
                self.config.context_menu_enabled,
                cx,
                |s| s.shell(None, !s.config.context_menu_enabled),
            ))
            .child(
                self.setting(
                    "",
                    "右键菜单项目",
                    if cfg!(windows) {
                        "排序适用于 Windows 11 级联菜单，经典菜单由系统排序"
                    } else if cfg!(target_os = "macos") {
                        "在 Finder 的「快速操作」或「服务」中使用"
                    } else {
                        "Dolphin 服务菜单、Nautilus 和 Nemo 的「脚本」菜单"
                    },
                    button("reset-menu", self.c, cx, |s, _, _| {
                        s.config.menu_items = config::AppConfig::default().menu_items;
                        s.sync_menu();
                    })
                    .child("恢复默认"),
                ),
            );
        for (i, &(action, on)) in self.config.menu_items.iter().enumerate() {
            let title = action.display_name().split('(').next().unwrap_or_default();
            let mut buttons = row().gap_1();
            for (label, to) in [("上移", i.saturating_sub(1)), ("下移", i + 1)] {
                if cfg!(windows) && i != to && to < self.config.menu_items.len() {
                    buttons = buttons.child(
                        button(format!("menu-{label}-{i}"), self.c, cx, move |s, _, _| {
                            s.config.menu_items.swap(i, to);
                            s.save_config();
                        })
                        .child(label),
                    );
                }
            }
            controls = controls.child(
                self.setting(
                    "",
                    title,
                    "",
                    buttons.child(
                        button(format!("menu-enabled-{i}"), self.c, cx, move |s, _, _| {
                            if on && s.config.visible_actions().len() == 1 {
                                s.message = Some("请至少保留一个菜单项目".into());
                                return;
                            }
                            s.config.menu_items[i].1 = !on;
                            s.sync_menu();
                        })
                        .when(on, |b| b.bg(self.c.selection))
                        .child(if on { "显示" } else { "隐藏" }),
                    ),
                ),
            );
        }
        controls
    }
    fn sync_menu(&mut self) {
        if self.config.context_menu_enabled {
            self.shell(None, true);
        } else {
            self.save_config();
        }
    }
    fn page(&self, page: usize, cx: &Context<Self>) -> Div {
        let p = &self.p;
        let c = self.c;
        let content = match page {
            0 => {
                col().child(self.setting("house", "启动时打开", "", self.select(Choice::Home, cx)))
            }
            1 => return self.appearance(cx),
            2 => col()
                .child(self.toggle("网格视图", p.grid, cx, |s| s.p.grid = !s.p.grid))
                .child(self.toggle("显示隐藏项", p.hidden, cx, |s| {
                    s.p.hidden = !s.p.hidden;
                    s.refilter();
                })),
            3 => {
                col().child(self.toggle("在新标签页中打开压缩包", p.new_tab, cx, |s| {
                    s.p.new_tab = !s.p.new_tab;
                }))
            }
            4 => self.layout_controls(cx),
            5 => col()
                .child(self.setting(
                    "folder",
                    "解压时遇到同名文件",
                    "",
                    self.select(Choice::Overwrite, cx),
                ))
                .child(self.setting(
                    "",
                    "临时解压目录",
                    &self.config.extract_temp_path,
                    self.select(Choice::Temp, cx),
                ))
                .child(self.setting(
                    "",
                    "ZIP 文件名编码",
                    "手动指定编码时，ZIP 仅支持浏览、测试和解压",
                    self.select(Choice::Encoding, cx),
                ))
                .child(self.toggle("解压成功时不弹窗", p.silent_extract, cx, |s| {
                    s.p.silent_extract = !s.p.silent_extract;
                }))
                .child(
                    self.toggle("解压完成后打开目录", p.open_extracted, cx, |s| {
                        s.p.open_extracted = !s.p.open_extracted;
                    }),
                )
                .child(self.toggle("解压时保留空文件夹", p.keep_dirs, cx, |s| {
                    s.p.keep_dirs = !s.p.keep_dirs;
                })),
            6 => col()
                .child(self.toggle("区分大小写", p.case, cx, |s| {
                    s.p.case = !s.p.case;
                    s.refilter();
                }))
                .child(self.toggle("搜索完整路径", p.full_path, cx, |s| {
                    s.p.full_path = !s.p.full_path;
                    s.refilter();
                })),
            7 => self.menu_settings(cx),
            8 => col()
                .child(self.toggle("启用快捷键", !p.no_keys, cx, |s| {
                    s.p.no_keys = !s.p.no_keys;
                }))
                .children(
                    [
                        ("打开", "Ctrl + O"),
                        ("搜索", "Ctrl + F"),
                        ("全选", "Ctrl + A"),
                        ("新建标签页", "Ctrl + T"),
                        ("关闭标签页", "Ctrl + W"),
                        ("重命名", "F2"),
                        ("刷新", "F5"),
                        ("删除", "Delete"),
                    ]
                    .map(|(name, key)| {
                        let shortcut = if cfg!(target_os = "macos") {
                            match key {
                                "F5" => "⌘ + R".into(),
                                "Delete" => "⌘ + Delete".into(),
                                _ => key.replace("Ctrl", "⌘"),
                            }
                        } else {
                            key.to_owned()
                        };
                        self.setting("", name, "", div().text_color(c.muted).child(shortcut))
                    }),
                ),
            9 if cfg!(target_os = "macos") => col()
                .child(self.setting(
                    "link",
                    "Finder 打开方式",
                    "将 mzip.app 拖入「应用程序」后，可在 Finder 中选择 mzip 打开归档",
                    div(),
                ))
                .child(self.setting(
                    "",
                    "设置默认应用",
                    "选择文件，按 ⌘ I，在「打开方式」中选择 mzip，然后点「全部更改」",
                    div(),
                )),
            9 => col()
                .when(!cfg!(windows), |d| {
                    d.child(self.setting(
                        "link",
                        "文件关联",
                        "添加到「打开方式」。默认应用请在文件管理器的文件属性中选择",
                        div(),
                    ))
                })
                .when(cfg!(windows), |d| {
                    d.child(
                        self.setting(
                            "link",
                            "文件关联",
                            "注册到打开方式，默认应用由 Windows 管理",
                            button("defaults", c, cx, |s, _, _| {
                                if let Err(e) = mzip_platform::open_default_apps_settings() {
                                    s.message = Some(e.to_string());
                                }
                            })
                            .child("默认应用"),
                        ),
                    )
                })
                .children(
                    mzip_platform::default_archive_extensions()
                        .into_iter()
                        .map(|ext| {
                            let on = self.config.associations.contains(&ext);
                            self.toggle(&format!(".{ext}"), on, cx, move |s| {
                                s.shell(Some(ext.clone()), !on);
                            })
                        }),
                ),
            _ => col()
                .child(self.setting("info", "mzip", "Rust + GPUI", env!("CARGO_PKG_VERSION")))
                .child(
                    self.setting(
                        "",
                        "诊断日志",
                        "保留最近七天的日志",
                        button("logs", c, cx, |s, _, _| {
                            if let Err(e) = mzip_platform::reveal_in_explorer(
                                &mzip_platform::logging::logs_dir(),
                            ) {
                                s.message = Some(e);
                            }
                        })
                        .child("查看日志"),
                    ),
                )
                .child(self.setting(
                    "",
                    "归档格式",
                    "ZIP、7z、TAR、GZ、BZ2、XZ、Zstandard、LZ4、ISO、UDF、RAR",
                    div(),
                )),
        };
        self.group(PAGES[page].1, content)
    }
    fn refilter(&mut self) {
        for t in &mut self.tabs {
            let q = std::mem::take(&mut t.query);
            t.filter(q, &self.p);
        }
    }
    pub fn preferences(&self, page: usize, cx: &Context<Self>) -> Div {
        let c = self.c;
        let q = self.lookup.read(cx).text().trim().to_lowercase();
        let nav = col()
            .id("nav")
            .w(unit(184.))
            .h_full()
            .overflow_y_scroll()
            .flex_shrink_0()
            .px(unit(9.))
            .py(unit(14.))
            .gap(unit(3.))
            .border_r_1()
            .border_color(c.line)
            .children(PAGES.iter().enumerate().map(|(i, &(g, label, _))| {
                let selected = page == i && q.is_empty();
                col()
                    .flex_shrink_0()
                    .when(i == 10, |d| d.child(self.rule().mx(unit(9.)).my(unit(9.))))
                    .child(
                        button(label, c, cx, move |s, w, cx| {
                            s.show_settings(Some(i), w, cx);
                        })
                        .justify_start()
                        .h(unit(34.))
                        .gap(unit(10.))
                        .px(unit(12.))
                        .text_size(unit(13.))
                        .child(glyph(g, 16., if selected { c.accent } else { c.muted }))
                        .child(label)
                        .when(selected, |d| {
                            d.bg(c.selection).font_weight(FontWeight::SEMIBOLD)
                        }),
                    )
            }));
        let pages: Vec<_> = PAGES
            .iter()
            .enumerate()
            .filter(|(i, (_, name, keywords))| {
                if q.is_empty() {
                    *i == page
                } else {
                    name.contains(&q) || keywords.contains(&q)
                }
            })
            .map(|(i, _)| self.page(i, cx))
            .collect();
        let panel = col()
            .id("settings-scroll")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .h_full()
            .flex_1()
            .min_w_0()
            .px(unit(24.))
            .py(unit(20.))
            .gap(unit(18.))
            .bg(c.bg)
            .when(pages.is_empty(), |d| d.child("没有匹配的设置"))
            .children(pages.into_iter().map(gpui::Styled::flex_shrink_0));
        row()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .text_size(unit(13.))
            .child(nav)
            .child(panel)
    }
}
