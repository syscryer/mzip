//! Native file drags. Archive members share the preview worker and its path checks.
use super::*;

pub(super) struct Prepared {
    source: PathBuf,
    names: Vec<String>,
    files: Option<FileDragPaths>,
    missed: bool,
    #[cfg(target_os = "linux")]
    x11: Option<u32>,
}

impl Prepared {
    fn ready(&mut self, files: FileDragPaths) {
        #[cfg(target_os = "linux")]
        if let Some(window) = self.x11 {
            let paths = files
                .entries()
                .iter()
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>();
            std::thread::spawn(move || {
                if let Err(err) = mzip_platform::xdnd::copy(window, &paths) {
                    eprintln!("X11 拖出失败：{err}");
                }
            });
        }
        self.files = Some(files);
    }
}

impl Mzip {
    pub(super) fn draggable(
        &self,
        row: Stateful<Div>,
        index: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let view = cx.weak_entity();
        let owner = view.clone();
        row.on_drag(index, move |_, _, w, cx| {
            let _ = view.update(cx, |s, cx| s.prepare_drag(w, cx));
            cx.new(|_| EmptyView)
        })
        .external_drag_payload(move |_: &usize, _, cx| {
            owner
                .update(cx, |s, _| {
                    let pending = s.drag_files.as_mut()?;
                    pending.missed = pending.files.is_none();
                    pending.files.clone().map(ExternalDragPayload::Files)
                })
                .ok()
                .flatten()
        })
    }

    fn prepare_drag(&mut self, _w: &Window, cx: &mut Context<Self>) {
        let previous = self.drag_files.take();
        if self.task.is_some() || self.navigation.is_some() {
            return;
        }
        let t = self.tab();
        let names = t.names();
        if names.is_empty() {
            return;
        }
        #[cfg(target_os = "linux")]
        let x11 = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match HasWindowHandle::window_handle(_w).ok().map(|h| h.as_raw()) {
                Some(RawWindowHandle::Xcb(h)) => Some(h.window.get()),
                _ => None,
            }
        };
        let mut drag = Prepared {
            source: t.path.clone(),
            names,
            files: None,
            missed: false,
            #[cfg(target_os = "linux")]
            x11,
        };
        if !t.archive {
            let Ok(base) = std::path::absolute(&t.path) else {
                return;
            };
            drag.ready(FileDragPaths::new(
                t.rows.iter().filter(|i| t.selected.contains(i)).map(|&i| {
                    let entry = &t.files[i];
                    (base.join(&entry.name), entry.is_dir())
                }),
            ));
        } else if let Some(old) = previous
            && old.source == drag.source
            && old.names == drag.names
            && let Some(files) = old.files
            && files.entries().iter().all(|(p, _)| p.exists())
        {
            drag.ready(files);
        } else {
            let base = config::extract_temp_base(&self.config, &t.path);
            self.run(self.request(actions::Op::Preview(true, base)));
            cx.notify();
        }
        self.drag_files = Some(drag);
    }

    pub(super) fn finish_drag(&mut self, paths: Vec<PathBuf>, cx: &Context<Self>) {
        if let Some(drag) = &mut self.drag_files {
            if drag.missed || !cx.has_active_drag() {
                self.message = Some("文件已准备好，请再次拖出所选项目".into());
                #[cfg(target_os = "linux")]
                {
                    drag.x11 = None;
                }
            }
            drag.ready(FileDragPaths::new(paths.into_iter().map(|path| {
                let directory = path.is_dir();
                (path, directory)
            })));
        }
    }
}
