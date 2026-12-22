use super::*;
use actions::Op;
use chrome::glyph;
use document::Navigation;
fn extract_mode(id: usize) -> Destination {
    match id {
        12 => Destination::Named,
        13 => Destination::Smart,
        _ => Destination::Exact,
    }
}
impl Mzip {
    pub fn sync_tab(&mut self, cx: &mut Context<Self>) {
        #[cfg(unix)]
        {
            self.drag_files = None;
        }
        self.navigation = None;
        let t = self.tab();
        let mut address = t.path.display().to_string();
        if !t.prefix.is_empty() {
            address.push('/');
            address.push_str(&t.prefix);
        }
        set(&self.address, address, cx);
        set(&self.search, t.query.clone(), cx);
        self.list.scroll_to_item(0, ScrollStrategy::Top);
        self.drag = None;
    }
    fn switch(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.active = idx;
        self.sync_tab(cx);
    }
    pub fn close_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.tabs.len() > 1 {
            self.tabs.remove(idx);
            self.active = self
                .active
                .saturating_sub(usize::from(idx < self.active))
                .min(self.tabs.len() - 1);
            self.sync_tab(cx);
        } else {
            self.open(home(self.p.home), false, cx);
        }
    }
    pub fn history(&mut self, nav: Navigation, cx: &mut Context<Self>) {
        let Some((path, prefix)) = self.tab().history.destination(nav).cloned() else {
            return;
        };
        if path == self.tab().path {
            self.tabs[self.active].change_folder(prefix, nav);
            self.filter(String::new());
            self.sync_tab(cx);
        } else {
            self.navigate(path, nav, cx);
        }
    }
    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        let t = &mut self.tabs[self.active];
        if t.prefix.is_empty() {
            if let Some(parent) = t.path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let path = parent.to_path_buf();
                self.open(path, false, cx);
            }
        } else {
            let parent = t
                .prefix
                .rsplit_once('/')
                .map_or_else(String::new, |(p, _)| p.to_owned());
            t.change_folder(parent, Navigation::Open);
            self.filter(String::new());
            self.sync_tab(cx);
        }
    }
    fn enter(&mut self, i: usize, cx: &mut Context<Self>) {
        let t = self.tab();
        let f = &t.files[i];
        if t.archive {
            if f.is_dir() {
                let folder = f.name.clone();
                self.tabs[self.active].change_folder(folder, Navigation::Open);
                self.filter(String::new());
                self.sync_tab(cx);
            } else {
                let base = config::extract_temp_base(&self.config, &t.path);
                let mut r = self.request(Op::Preview(false, base));
                r.names = vec![f.name.clone()];
                self.run(r);
            }
        } else {
            let path = t.path.join(&f.name);
            if f.is_dir() || backend_for(&path).is_some() {
                self.open(path, !f.is_dir() && self.p.new_tab, cx);
            } else {
                self.open_external(&path);
            }
        }
    }
    #[cfg(windows)]
    pub fn drag_out(&mut self) {
        let t = self.tab();
        if t.selected.is_empty() {
            return;
        }
        if t.archive {
            let base = config::extract_temp_base(&self.config, &t.path);
            self.run(self.request(Op::Preview(true, base)));
        } else {
            self.copy_drag(&t.names().iter().map(|n| t.path.join(n)).collect::<Vec<_>>());
        }
    }
    pub fn dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.task.is_some()
            || self.dialog.is_some()
            || self.settings.is_some()
            || self.message.is_some()
        {
            return;
        }
        if paths.len() == 1 && backend_for(&paths[0]).is_some() {
            self.open(paths[0].clone(), self.p.new_tab, cx);
        } else if !self.tab().editable() {
            self.message = Some("当前归档只支持读取，请先解压文件".into());
        } else if self.tab().archive {
            self.prompt(self.request(Op::Add(paths)), false, cx);
        } else {
            self.compress(paths, cx);
        }
        cx.notify();
    }
    pub fn pick(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new().pick_file() {
            self.open(path, self.p.new_tab, cx);
        }
    }
    pub fn available(&self, id: usize) -> bool {
        let tab = self.tab();
        match id {
            1 | 4 | 5 | 11 => tab.editable(),
            6 | 7 => tab.archive && tab.editable(),
            10 => !tab.archive,
            _ => true,
        }
    }
    pub fn command(&mut self, id: usize, w: &mut Window, cx: &mut Context<Self>) {
        let t = self.tab();
        let archive = t.archive;
        if !self.available(id) {
            self.message = Some("此操作不适用于当前目录或归档".into());
            return;
        }
        let first = t.rows.iter().copied().find(|i| t.selected.contains(i));
        let paths = || {
            t.names()
                .iter()
                .map(|name| t.path.join(name))
                .collect::<Vec<_>>()
        };
        match id {
            0 => {
                if let Some(i) = first {
                    self.enter(i, cx);
                } else {
                    self.pick(cx);
                }
            }
            1 | 11 => {
                let files = if id == 11 {
                    rfd::FileDialog::new().pick_folder().map(|p| vec![p])
                } else if !archive && first.is_some() {
                    Some(paths())
                } else {
                    rfd::FileDialog::new().pick_files()
                };
                if let Some(files) = files {
                    if archive {
                        self.prompt(self.request(Op::Add(files)), false, cx);
                    } else {
                        self.compress(files, cx);
                    }
                }
            }
            2 | 3 | 12 | 13 => {
                if !archive && id != 3 {
                    let files = paths();
                    if files.is_empty() {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.extract_paths(files, extract_mode(id), cx);
                        }
                    } else {
                        self.extract_paths(files, extract_mode(id), cx);
                    }
                    return;
                }
                let mut r = self.request(if id == 3 { Op::Test } else { Op::Extract });
                if !archive {
                    let files = paths();
                    if files.len() != 1 || backend_for(&files[0]).is_none() {
                        self.message = Some("请选择一个压缩包或镜像文件".into());
                        return;
                    }
                    r.path.clone_from(&files[0]);
                    r.names.clear();
                }
                if id == 3 {
                    self.run(r);
                } else {
                    r.target = extraction::output_dir(&r.path);
                    r.batch.mode = extract_mode(id);
                    if id == 2 {
                        self.prompt(r, false, cx);
                    } else {
                        self.run(r);
                    }
                }
            }
            14 => {
                if archive {
                    self.checksum(t.path.clone());
                } else if t.selected.len() > 1 {
                    self.message = Some("每次请选择一个文件进行校验".into());
                } else if let Some(path) =
                    paths().pop().or_else(|| rfd::FileDialog::new().pick_file())
                {
                    self.checksum(path);
                }
            }
            4..=7 => {
                let Some(i) = first else {
                    self.message = Some("请先选择项目".into());
                    return;
                };
                if id == 4 && t.selected.len() != 1 {
                    self.message = Some("每次只能重命名一个项目".into());
                    return;
                }
                if id >= 6 && !archive {
                    self.message = Some("请在压缩包内选择条目".into());
                    return;
                }
                let mut req = self.request(match id {
                    4 => Op::Rename,
                    5 => Op::Delete,
                    _ => Op::Transfer(id == 7),
                });
                if id == 4 {
                    req.target = t.files[i].file_name().into();
                }
                self.prompt(req, false, cx);
            }
            8 => {
                let target = if archive || first.is_none() {
                    t.path.clone()
                } else {
                    paths()[0].clone()
                };
                if let Err(e) = mzip_platform::reveal_in_explorer(&target) {
                    self.message = Some(e);
                }
            }
            9 => {
                self.tabs[self.active].selected = t.rows.iter().copied().collect();
            }
            10 => {
                if archive {
                    self.message = Some("请在磁盘目录中新建文件夹".into());
                } else {
                    self.prompt(self.request(Op::Folder), false, cx);
                }
            }
            _ => self.popup = Some((Choice::Commands, w.mouse_position())),
        }
        cx.notify();
    }
    pub fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        let ctrl = e.keystroke.modifiers.secondary(cx);
        if key == "escape" {
            self.navigation = None;
            if self.message.is_some() || self.dialog.is_some() || self.popup.is_some() {
                self.dismiss(cx);
            } else if self.settings.is_some() {
                self.show_settings(None, w, cx);
            } else {
                self.tabs[self.active].selected.clear();
                set(&self.search, String::new(), cx);
                self.focus.focus(w, cx);
            }
            cx.notify();
            return;
        }
        if self.task.is_some() || self.popup.is_some() {
            return;
        }
        if self.message.is_some() || self.dialog.is_some() {
            if key == "enter" && !e.is_held {
                if self.message.is_some() {
                    self.dismiss(cx);
                } else {
                    self.submit(cx);
                }
                cx.notify();
            }
            return;
        }
        if cfg!(target_os = "macos")
            && ctrl
            && !self.p.no_keys
            && !e.is_held
            && self.menu_command(key, w, cx)
        {
            return;
        }
        if self.settings.is_some() {
            return;
        }
        if self.address.focus_handle(cx).is_focused(w) {
            if key == "enter" {
                let text = self.address.read(cx).text();
                let t = self.tab();
                if t.archive
                    && let Some(prefix) = text.strip_prefix(&format!("{}/", t.path.display()))
                    && t.files.iter().any(|f| f.is_dir() && f.name == prefix)
                {
                    self.tabs[self.active].change_folder(prefix.to_owned(), Navigation::Open);
                    self.filter(String::new());
                    self.sync_tab(cx);
                    self.focus.focus(w, cx);
                    cx.notify();
                    return;
                }
                let path = PathBuf::from(text);
                self.focus.focus(w, cx);
                self.open(path, false, cx);
                cx.notify();
            }
            return;
        }
        if self.search.focus_handle(cx).is_focused(w) {
            if key == "enter" {
                self.focus.focus(w, cx);
            }
            return;
        }
        if self.p.no_keys {
            return;
        }
        if e.keystroke.modifiers.alt && matches!(key, "left" | "right") {
            self.history(
                if key == "left" {
                    Navigation::Back
                } else {
                    Navigation::Forward
                },
                cx,
            );
            cx.notify();
            return;
        }
        if cfg!(target_os = "macos") && ctrl {
            match key {
                "r" => self.open(self.tab().path.clone(), false, cx),
                "up" => self.go_up(cx),
                "down" => self.command(0, w, cx),
                "backspace" => self.command(5, w, cx),
                "[" => self.history(Navigation::Back, cx),
                "]" => self.history(Navigation::Forward, cx),
                "a" => self.command(9, w, cx),
                _ => return,
            }
            cx.notify();
            return;
        }
        match (ctrl, key) {
            (true, "o") => self.pick(cx),
            (true, "a") => self.command(9, w, cx),
            (true, "f") => self.search.focus_handle(cx).focus(w, cx),
            (true, "t") => self.open(home(self.p.home), true, cx),
            (true, "w") => self.close_tab(self.active, cx),
            (false, "f5") => self.open(self.tab().path.clone(), false, cx),
            (false, "backspace") => self.go_up(cx),
            (false, "f2") => self.command(4, w, cx),
            (false, "delete") => self.command(5, w, cx),
            (false, "enter") => self.command(0, w, cx),
            (false, "up" | "down") if !self.tab().rows.is_empty() => {
                let t = &mut self.tabs[self.active];
                let n = t.anchor.map_or(0, |i| {
                    if key == "up" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(t.rows.len() - 1)
                    }
                });
                t.selected.clear();
                t.selected.insert(t.rows[n]);
                t.anchor = Some(n);
                self.list.scroll_to_item(n, ScrollStrategy::Nearest);
            }
            _ => return,
        }
        cx.notify();
    }
    fn entry(&self, slot: usize, cx: &Context<Self>) -> Stateful<Div> {
        let tab = self.tab();
        let index = tab.rows[slot];
        let file = &tab.files[index];
        let colors = self.c;
        let prefs = &self.p;
        let selected = tab.selected.contains(&index);
        let name = if tab.query.is_empty() {
            file.file_name()
        } else {
            &file.name
        }
        .to_owned();
        let ext = Path::new(file.file_name())
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (symbol, color) = if file.is_dir() {
            ("folder", rgb(0xf59e0b).into())
        } else if backend_for(Path::new(&file.name)).is_some() {
            ("file-archive", rgb(0x8954dc).into())
        } else {
            match ext.as_str() {
                "png" | "jpeg" | "jpg" | "bmp" | "gif" | "webp" => {
                    ("file-image", rgb(0x168560).into())
                }
                "txt" | "md" | "doc" | "docx" | "pdf" => ("file-text", colors.accent),
                "xls" | "xlsx" | "csv" => ("file-spreadsheet", rgb(0x168560).into()),
                _ => ("file", colors.muted),
            }
        };
        let kind = if file.is_dir() {
            "文件夹".to_owned()
        } else if ext.is_empty() {
            "文件".to_owned()
        } else {
            format!("{} 文件", ext.to_ascii_uppercase())
        };
        let label = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(unit(13.5))
            .child(name);
        let height = [25., 30., 39.][prefs.density];
        let checkbox = row()
            .id(("check-entry", slot))
            .size(unit(14.))
            .flex_shrink_0()
            .rounded_sm()
            .justify_center()
            .border_1()
            .border_color(if selected {
                colors.accent
            } else {
                colors.muted.opacity(0.43)
            })
            .when(selected, |d| {
                d.bg(colors.accent).child(
                    icon("\u{e73e}")
                        .text_size(unit(10.))
                        .text_color(colors.card),
                )
            })
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |s, _, w, cx| {
                cx.stop_propagation();
                s.focus.focus(w, cx);
                let tab = &mut s.tabs[s.active];
                if !tab.selected.remove(&index) {
                    tab.selected.insert(index);
                }
                tab.anchor = Some(slot);
                cx.notify();
            }));
        let data = |text: String, width| {
            div()
                .w(unit(width))
                .truncate()
                .text_color(colors.muted)
                .text_size(unit(12.5))
                .child(text)
        };
        let item = if prefs.grid {
            col()
                .flex_1()
                .min_w_0()
                .items_center()
                .h(unit(height + 61.))
                .justify_center()
                .gap_2()
                .child(glyph(symbol, 32., color))
                .child(label.flex_none().max_w_full())
        } else {
            row()
                .w_full()
                .h(unit(height))
                .gap(unit(8.))
                .child(checkbox)
                .child(glyph(symbol, 16., color))
                .child(label)
                .when(file.is_encrypted, |d| {
                    #[cfg(windows)]
                    let d = d.child(icon("\u{e72e}").text_color(colors.muted));
                    #[cfg(unix)]
                    let d = d.child(glyph("lock", 14., colors.muted));
                    d
                })
                .child(data(
                    if file.is_dir() {
                        String::new()
                    } else {
                        format_bytes(file.size)
                    },
                    102.,
                ))
                .child(data(kind, 142.))
                .when(tab.archive && !prefs.layout.hide_packed, |d| {
                    d.child(data(
                        if file.is_dir() {
                            String::new()
                        } else {
                            format_bytes(file.compressed_size)
                        },
                        99.,
                    ))
                })
                .when(!prefs.layout.hide_date, |d| {
                    d.child(data(
                        file.modified
                            .and_then(mzip_platform::time::format_local_datetime)
                            .unwrap_or_else(|| "—".into()),
                        171.,
                    ))
                })
        };
        let row = item
            .id(("row", slot))
            .px(unit(11.))
            .rounded_md()
            .when(selected, |d| d.bg(colors.selection))
            .hover(move |s| {
                s.bg(if selected {
                    colors.selection
                } else {
                    colors.hover
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                    s.focus.focus(w, cx);
                    let tab = &mut s.tabs[s.active];
                    if e.modifiers.shift {
                        let a = tab.anchor.unwrap_or(slot);
                        tab.selected.clear();
                        tab.selected.extend(&tab.rows[a.min(slot)..=a.max(slot)]);
                    } else {
                        if e.modifiers.secondary(cx) {
                            if !tab.selected.remove(&index) {
                                tab.selected.insert(index);
                            }
                        } else if !tab.selected.contains(&index) {
                            tab.selected.clear();
                            tab.selected.insert(index);
                        }
                        tab.anchor = Some(slot);
                    }
                    #[cfg(windows)]
                    {
                        s.drag = Some(index);
                    }
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                s.drag = None;
                if !e.modifiers().secondary(cx) && !e.modifiers().shift {
                    let tab = &mut s.tabs[s.active];
                    tab.selected.clear();
                    tab.selected.insert(index);
                }
                if e.click_count() == 2 {
                    s.enter(index, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                    let tab = &mut s.tabs[s.active];
                    if !tab.selected.contains(&index) {
                        tab.selected.clear();
                        tab.selected.insert(index);
                    }
                    s.popup = Some((Choice::Commands, e.position));
                    cx.notify();
                }),
            );
        #[cfg(unix)]
        let row = self.draggable(row, index, cx);
        row
    }
    fn files(&self, w: &Window, cx: &Context<Self>) -> Div {
        let colors = self.c;
        let tab = self.tab();
        let prefs = &self.p;
        let mut columns = 1;
        if prefs.grid {
            let width = f32::from(w.viewport_size().width) / theme::SCALES[prefs.zoom]
                - if prefs.layout.hide_nav { 0. } else { 192. };
            while width >= (columns + 1) as f32 * 137. {
                columns += 1;
            }
        }
        let len = tab.rows.len();
        let heading = row()
            .h(unit(30.))
            .bg(colors.bg)
            .px(unit(11.))
            .pl(unit(57.))
            .gap(unit(8.))
            .text_color(colors.muted)
            .text_size(unit(12.5))
            .border_b_1()
            .border_color(colors.line)
            .children(
                [
                    (0, "名称"),
                    (1, "大小"),
                    (4, "类型"),
                    (2, "压缩后"),
                    (3, "修改日期"),
                ]
                .into_iter()
                .filter(|(index, _)| match index {
                    2 => tab.archive && !prefs.layout.hide_packed,
                    3 => !prefs.layout.hide_date,
                    _ => true,
                })
                .map(|(index, title)| {
                    let b = button(title, colors, cx, move |s, _, _| {
                        s.sort_by(index);
                    })
                    .justify_start()
                    .px_0()
                    .child(title)
                    .when(index == tab.sort, |d| {
                        d.child(
                            icon(if tab.reverse { "\u{e70d}" } else { "\u{e70e}" })
                                .text_size(unit(9.)),
                        )
                    });
                    if index == 0 {
                        b.flex_1()
                    } else {
                        b.w(unit(match index {
                            1 => 102.,
                            3 => 171.,
                            4 => 142.,
                            _ => 99.,
                        }))
                    }
                }),
            );
        col()
            .flex_1()
            .min_h_0()
            .relative()
            .bg(colors.card)
            .overflow_hidden()
            .when_some(prefs.picture.clone(), |d, path| {
                d.child(
                    img(path)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .opacity(0.18),
                )
            })
            .when(!prefs.grid, |d| d.child(heading))
            .when(len == 0, |d| {
                d.child(
                    row()
                        .flex_1()
                        .justify_center()
                        .text_color(colors.muted)
                        .child(if tab.query.is_empty() {
                            "此处没有文件"
                        } else {
                            "没有匹配的文件"
                        }),
                )
            })
            .when(len > 0, |d| {
                d.child(
                    div().flex_1().min_h_0().child(
                        uniform_list(
                            "entries",
                            len.div_ceil(columns),
                            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|slot| {
                                        row().w_full().children(
                                            (slot * columns..(slot + 1) * columns).map(|index| {
                                                if index < len {
                                                    s.entry(index, cx).into_any_element()
                                                } else {
                                                    div().flex_1().into_any_element()
                                                }
                                            }),
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.list)
                        .size_full(),
                    ),
                )
            })
    }
    pub fn browser(&self, w: &Window, cx: &Context<Self>) -> Div {
        let c = self.c;
        let t = self.tab();
        let p = &self.p;
        let tabs = row()
            .id("tabs")
            .overflow_x_scroll()
            .min_w_0()
            .gap_1()
            .children(self.tabs.iter().enumerate().map(|(i, t)| {
                row()
                    .flex_shrink_0()
                    .h(unit(28.))
                    .rounded_t_md()
                    .border_b_2()
                    .border_color(transparent_black())
                    .when(i == self.active, |d| d.bg(c.card).border_color(c.accent))
                    .child(
                        button(format!("tab{i}"), c, cx, move |s, _, cx| s.switch(i, cx))
                            .h(unit(26.))
                            .justify_start()
                            .min_w(unit(132.))
                            .child(glyph(
                                if t.archive { "file-archive" } else { "folder" },
                                14.,
                                if t.archive {
                                    rgb(0x8454db).into()
                                } else {
                                    rgb(0xf59e0b).into()
                                },
                            ))
                            .child(div().max_w(unit(180.)).truncate().child(t.label())),
                    )
                    .child(
                        button(format!("close{i}"), c, cx, move |s, _, cx| {
                            s.close_tab(i, cx);
                        })
                        .size(unit(24.))
                        .px_0()
                        .child(glyph("x", 11., c.muted)),
                    )
            }))
            .child(
                button("new", c, cx, |s, _, cx| s.open(home(s.p.home), true, cx))
                    .child(glyph("plus", 14., c.muted)),
            );
        let user = &self.user;
        let nav = col()
            .w(unit(175.))
            .p_2()
            .gap_1()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_color(c.muted)
                    .text_size(unit(12.))
                    .child("快速访问"),
            )
            .children(
                {
                    #[cfg(windows)]
                    let symbols = ["\u{e80f}", "\u{e7f4}", "\u{e896}", "\u{e8a5}", "\u{eb9f}"];
                    #[cfg(unix)]
                    let symbols = ["house", "monitor", "download", "file-text", "file-image"];
                    [
                        ("主页", symbols[0], user.clone()),
                        ("桌面", symbols[1], self.desktop.clone()),
                        ("下载", symbols[2], self.sidebar_dirs[0].clone()),
                        ("文档", symbols[3], self.sidebar_dirs[1].clone()),
                        ("图片", symbols[4], self.sidebar_dirs[2].clone()),
                    ]
                }
                .into_iter()
                .map(|(title, g, path)| {
                    let active = t.path == path;
                    button(title, c, cx, move |s, _, cx| {
                        if s.tab().path == path && s.tab().query.is_empty() {
                            s.navigation = None;
                        } else {
                            s.open(path.clone(), false, cx);
                        }
                    })
                    .justify_start()
                    .child({
                        #[cfg(windows)]
                        let symbol = icon(g).text_color(c.accent);
                        #[cfg(unix)]
                        let symbol = row().child(glyph(g, 15., c.accent));
                        symbol
                    })
                    .child(title)
                    .when(active, |d| d.bg(c.hover))
                }),
            )
            .child(
                button("folder", c, cx, |s, _, cx| {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        s.open(path, false, cx);
                    }
                })
                .justify_start()
                .child(icon("\u{e8b7}"))
                .child("选择目录…"),
            );
        let status = row()
            .h(unit(26.))
            .bg(c.bg)
            .border_t_1()
            .border_color(c.line)
            .px_3()
            .gap_4()
            .text_size(unit(12.))
            .text_color(c.muted)
            .child(format!("{} 个条目", t.rows.len()))
            .child(format_bytes(t.total))
            .when(!t.editable(), |d| d.child("只读"))
            .when(!t.selected.is_empty(), |d| {
                d.child(format!("已选择 {} 项", t.selected.len()))
            });
        col()
            .flex_1()
            .min_h_0()
            .when(!p.layout.hide_tools, |d| d.child(self.tools(cx)))
            .child(
                row()
                    .h(unit(35.))
                    .px(unit(12.))
                    .border_b_1()
                    .border_color(c.line)
                    .text_size(unit(13.))
                    .child(tabs),
            )
            .child(self.location_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(!p.layout.hide_nav, |d| d.child(nav))
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .rounded_tl_lg()
                            .bg(c.bg)
                            .child(self.files(w, cx))
                            .when(!p.layout.hide_status, |d| d.child(status)),
                    ),
            )
    }
}
