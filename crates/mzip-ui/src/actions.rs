use super::*;
use chrome::glyph;
use document::Navigation;
use mzip_core::{
    ArchiveBackend, CancelToken, CompressionLevel, CreateOptions, ExtractOptions, MzipError,
    OverwritePolicy, Progress, TaskContext, path::sanitize_entry_path,
};
use std::fmt::Write as _;
use std::fs;
use std::time::Instant;
use tempfile::TempDir;

// 组合扩展名优先匹配，避免把 .tar.zst 当作 .zst。
const EXT: [&str; 13] = [
    "zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4", "zst", "lz4", "gz",
    "bz2", "xz",
];
const FIRST_STREAM: usize = 8;

fn format_index(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    EXT.iter()
        .position(|ext| lower.ends_with(&format!(".{ext}")))
}

fn output_name(text: &str, format: usize, inputs: &[PathBuf]) -> String {
    let base = format_index(text).map_or(text, |old| &text[..text.len() - EXT[old].len() - 1]);
    // 单流以去掉压缩后缀的名字解压，保留原文件的扩展名。
    if let [file] = inputs {
        let stem = file.with_extension("");
        if Path::new(base) == stem || Path::new(base) == file {
            // 名为 *.tar 的源文件追加 .zst 会被当成 TAR 组合流。
            let name = if format >= FIRST_STREAM
                && !file
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tar"))
            {
                file
            } else {
                &stem
            };
            return format!("{}.{}", name.display(), EXT[format]);
        }
    }
    format!("{base}.{}", EXT[format])
}

#[derive(Clone)]
pub enum Op {
    Load(Navigation),
    Create(Vec<PathBuf>),
    Add(Vec<PathBuf>),
    Extract,
    Checksum,
    Test,
    Preview(bool, PathBuf),
    Rename,
    Delete,
    Transfer(bool),
    Folder,
    Color,
}
impl Op {
    fn icon(&self) -> &'static str {
        match self {
            Self::Extract => "package-open",
            Self::Add(_) | Self::Create(_) => "file-archive",
            Self::Checksum | Self::Test => "circle-check-big",
            Self::Rename => "file-text",
            Self::Delete => "trash",
            Self::Transfer(_) => "copy",
            Self::Folder => "folder-plus",
            Self::Color => "palette",
            Self::Load(_) | Self::Preview(..) => "folder",
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Self::Load(_) => "打开",
            Self::Create(_) => "压缩",
            Self::Add(_) => "添加到压缩包",
            Self::Extract => "解压",
            Self::Checksum => "文件校验",
            Self::Test => "测试压缩包",
            Self::Preview(true, _) => "拖出文件",
            Self::Preview(false, _) => "打开文件",
            Self::Rename => "重命名",
            Self::Delete => "删除所选项目",
            Self::Transfer(false) => "复制到压缩包",
            Self::Transfer(true) => "移动到压缩包",
            Self::Folder => "新建文件夹",
            Self::Color => "自定义强调色",
        }
    }
}
#[derive(Clone)]
pub struct Request {
    pub op: Op,
    pub path: PathBuf,
    pub names: Vec<String>,
    pub target: PathBuf,
    pub password: Option<String>,
    pub create: CreateOptions,
    pub policy: usize,
    pub keep_dirs: bool,
    pub encoding: NameEncoding,
    pub batch: Batch,
}
fn error(text: impl ToString) -> MzipError {
    MzipError::UnsupportedFeature(text.to_string())
}
fn backend(path: &Path) -> Result<&'static dyn ArchiveBackend, MzipError> {
    backend_for(path).ok_or_else(|| MzipError::UnsupportedFormat(path.display().to_string()))
}
fn single_name(value: &Path) -> Result<(), MzipError> {
    let name = value.to_string_lossy();
    if name.contains(['/', '\\']) || name.trim().is_empty() {
        return Err(error("请输入单个有效文件名"));
    }
    sanitize_entry_path(&name)?;
    Ok(())
}
impl Request {
    fn transfer_extension(&self) -> &'static str {
        if mzip_core::ArchiveFormat::detect(&self.path) == Some(mzip_core::ArchiveFormat::SevenZ) {
            "7z"
        } else {
            "zip"
        }
    }

    fn validate_transfer(&self) -> Result<(), MzipError> {
        let extension = self.transfer_extension();
        let invalid = |message| MzipError::InvalidInput {
            path: self.target.clone(),
            message,
        };
        if !self
            .target
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
            || !self.target.is_file()
        {
            return Err(invalid(format!("请选择已有的 .{extension} 压缩包")));
        }
        if self.path.canonicalize()? == self.target.canonicalize()? {
            return Err(invalid("请选择另一个目标压缩包".into()));
        }
        Ok(())
    }

    /// 只查看已加载的目录。外部入口和批量任务由后端按需请求密码。
    fn needs_extract_password(&self, tab: &Tab) -> bool {
        if !matches!(self.op, Op::Extract)
            || !tab.archive
            || self.path != tab.path
            || self.password.is_some()
            || self.batch.paths.len() > 1
        {
            return false;
        }
        let selection = ExtractOptions {
            entries: (!self.names.is_empty()).then(|| self.names.clone()),
            ..Default::default()
        };
        let selected = selection.entry_matcher();
        tab.files
            .iter()
            .any(|entry| entry.is_encrypted && selected(&entry.name))
    }

    fn run(&self, ctx: &TaskContext) -> Result<Done, MzipError> {
        let path = &self.path;
        let target = &self.target;
        let password = self.password.as_deref();
        let names = &self.names;
        let extract = ExtractOptions {
            password: if self.batch.paths.len() > 1
                && mzip_core::ArchiveFormat::detect(path)
                    .is_some_and(|f| !f.capabilities().supports_password)
            {
                None
            } else {
                self.password.clone()
            },
            overwrite: [
                OverwritePolicy::AutoRename,
                OverwritePolicy::Skip,
                OverwritePolicy::Overwrite,
            ][self.policy],
            entries: (!names.is_empty()).then(|| names.clone()),
            keep_empty_dirs: self.keep_dirs,
            ..ExtractOptions::default()
        };
        match &self.op {
            Op::Load(new) => {
                return Tab::load(path.clone(), self.password.clone(), self.encoding)
                    .map(|tab| Done::Loaded(Box::new(tab), *new));
            }
            Op::Create(inputs) => {
                let mut opts = self.create.clone();
                opts.password.clone_from(&self.password);
                backend(target)?.create(target, inputs, &opts, ctx)?;
                return Ok(Done::Created(target.clone()));
            }
            Op::Add(inputs) => {
                let mut opts = self.create.clone();
                opts.password.clone_from(&self.password);
                backend(path)?.add_entries(path, inputs, &opts, ctx)?;
            }
            Op::Extract => {
                let (dest, summary) =
                    extraction::run(path, target, self.batch.mode, &extract, ctx, self.encoding)?;
                return Ok(Done::Extracted(dest, summary));
            }
            Op::Checksum => return mzip_core::checksum::checksum_file(path, ctx).map(Done::Hashes),
            Op::Test => {
                backend(path)?.test_with_password(path, password, ctx)?;
                return Ok(Done::Info("测试完成，未发现错误".into()));
            }
            Op::Preview(drag, base) => {
                fs::create_dir_all(base)?;
                let dir = tempfile::Builder::new().prefix("mzip-").tempdir_in(base)?;
                let paths = names
                    .iter()
                    .map(|name| sanitize_entry_path(name).map(|rel| dir.path().join(rel)))
                    .collect::<Result<Vec<_>, _>>()?;
                let opts = ExtractOptions {
                    overwrite: OverwritePolicy::Skip,
                    ..extract
                };
                let summary = extraction::extract(path, dir.path(), &opts, ctx, self.encoding)?;
                if let Some(skip) = summary.skipped.first() {
                    return Err(error(&skip.reason));
                }
                for item in &paths {
                    if !item.canonicalize()?.starts_with(dir.path().canonicalize()?) {
                        return Err(error("条目超出临时目录"));
                    }
                }
                return Ok(Done::Files(dir, paths, *drag));
            }
            Op::Folder => {
                single_name(target)?;
                fs::create_dir(path.join(target))?;
            }
            Op::Rename => {
                single_name(target)?;
                let from = names.first().ok_or_else(|| error("请选择一个项目"))?;
                if path.is_dir() {
                    let to = path.join(target);
                    if to.exists() {
                        return Err(error("同名文件已存在"));
                    }
                    fs::rename(path.join(from), to)?;
                } else {
                    let name = target.to_string_lossy();
                    let to = from.rsplit_once('/').map_or_else(
                        || name.to_string(),
                        |(prefix, _)| format!("{prefix}/{name}"),
                    );
                    backend(path)?.rename_entry(path, from, &to, password, ctx)?;
                }
            }
            Op::Delete => {
                if path.is_dir() {
                    trash::delete_all(names.iter().map(|n| path.join(n))).map_err(error)?;
                } else {
                    backend(path)?.remove_entries(path, names, password, ctx)?;
                }
            }
            Op::Transfer(moving) => {
                self.validate_transfer()?;
                let format = backend(path)?;
                if *moving {
                    format.move_entries(path, target, names, None, password, ctx)?;
                } else {
                    format.copy_entries(path, target, names, None, password, ctx)?;
                }
            }
            Op::Color => unreachable!(),
        }
        Ok(Done::Reload)
    }
}
pub enum Done {
    Loaded(Box<Tab>, Navigation),
    Created(PathBuf),
    Reload,
    Info(String),
    Extracted(PathBuf, mzip_core::ExtractSummary),
    Hashes(mzip_core::checksum::Checksums),
    Files(TempDir, Vec<PathBuf>, bool),
}
pub type Output = Result<Done, MzipError>;
const PROGRESS_DELAY: Duration = Duration::from_millis(220);
pub struct Job {
    started: Instant,
    pub visible: bool,
    request: Request,
    ctx: TaskContext,
    progress: Arc<Mutex<Option<Progress>>>,
}
pub struct Dialog {
    request: Request,
    hashes: Option<mzip_core::checksum::Checksums>,
    value: Entity<TextInput>,
    secret: Entity<TextInput>,
    volume: Entity<TextInput>,
    comment: Entity<TextInput>,
    pub format: usize,
    pub level: usize,
    pub overwrite: usize,
    solid: bool,
    encrypt: bool,
    retry: bool,
    extract_password: bool,
    single_file: bool,
    pending_focus: bool,
}
impl Dialog {
    fn show_password(&self) -> bool {
        self.retry
            || self.extract_password
            || matches!(self.request.op, Op::Add(_))
            || matches!(self.request.op, Op::Create(_)) && self.format < 2
    }

    pub fn merged(&self) -> bool {
        self.request.batch.mode == Destination::Exact
    }
    pub fn set_merged(&mut self, merged: bool) {
        self.request.batch.mode = if merged {
            Destination::Exact
        } else {
            Destination::Separate
        };
    }
    pub fn focus_once(&mut self, w: &mut Window, cx: &mut App) {
        if !std::mem::take(&mut self.pending_focus) {
            return;
        }
        let field = if self.retry || matches!(self.request.op, Op::Add(_)) {
            &self.secret
        } else if matches!(self.request.op, Op::Delete) {
            return;
        } else {
            &self.value
        };
        field.focus_handle(cx).focus(w, cx);
    }

    pub fn format_available(&self, index: usize) -> bool {
        index < FIRST_STREAM || self.single_file
    }

    pub fn set_extension(&self, cx: &mut App) {
        let text = self.value.read(cx).text();
        if let Op::Create(inputs) = &self.request.op {
            set(&self.value, output_name(&text, self.format, inputs), cx);
        }
    }
}
impl Mzip {
    pub fn request(&self, op: Op) -> Request {
        let t = self.tab();
        let no_selection = matches!(op, Op::Load(_)) || t.selected.is_empty();
        Request {
            op,
            path: t.path.clone(),
            names: if no_selection { Vec::new() } else { t.names() },
            target: PathBuf::default(),
            password: t.password.clone(),
            create: CreateOptions::default(),
            policy: self.p.overwrite,
            keep_dirs: self.p.keep_dirs,
            encoding: if t.archive {
                t.encoding
            } else {
                dispatch::encoding(self.p.zip_encoding)
            },
            batch: Batch::default(),
        }
    }
    pub fn open(&mut self, path: PathBuf, new: bool, cx: &mut Context<Self>) {
        self.navigate(
            path,
            if new {
                Navigation::NewTab
            } else {
                Navigation::Open
            },
            cx,
        );
    }
    pub fn navigate(&mut self, path: PathBuf, nav: Navigation, cx: &mut Context<Self>) {
        let password = (self.tab().path == path)
            .then(|| self.tab().password.clone())
            .flatten();
        let req = Request {
            path,
            password,
            encoding: dispatch::encoding(self.p.zip_encoding),
            ..self.request(Op::Load(nav))
        };
        self.load(req, cx);
    }
    // Navigation does not join the modal job queue. Replacing the foreground task
    // cancels its continuation, so a late read cannot overwrite a newer selection.
    fn load(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        self.drag = None;
        let read = cx.background_spawn(async move {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                request.run(&TaskContext::new())
            }))
            .unwrap_or_else(|_| Err(error("读取目录失败")));
            (request, result)
        });
        self.navigation = Some(cx.spawn(async move |weak, cx| {
            let (request, result) = read.await;
            let _ = weak.update(cx, |s, cx| {
                s.navigation = None;
                s.finish(request, result, cx);
                cx.notify();
            });
        }));
    }
    pub fn start(&mut self, action: StartupAction, cx: &mut Context<Self>) {
        match action {
            StartupAction::Settings => self.settings = Some(1),
            StartupAction::Browse => self.open(home(self.p.home), false, cx),
            StartupAction::Open(path) => self.open(path, false, cx),
            StartupAction::CompressDialog(paths) => self.compress(paths, cx),
            StartupAction::CompressDirect { output, inputs } => {
                let mut req = self.request(Op::Create(inputs));
                req.target = output;
                if req.target.exists() {
                    self.prompt(req, false, cx);
                } else {
                    self.run(req);
                }
            }
            StartupAction::Extract { paths, mode } => self.extract_paths(paths, mode, cx),
            StartupAction::Checksum(path) => self.checksum(path),
        }
    }
    pub fn checksum(&mut self, path: PathBuf) {
        self.run(Request {
            path,
            ..self.request(Op::Checksum)
        });
    }
    pub fn extract_paths(
        &mut self,
        paths: Vec<PathBuf>,
        mode: Destination,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = paths.first() else { return };
        if paths.iter().any(|p| backend_for(p).is_none()) {
            self.message = Some("请选择支持的压缩包或镜像文件".into());
            return;
        }
        let prompt = mode == Destination::Exact;
        let separate = paths.len() > 1 && prompt;
        let req = Request {
            path: first.clone(),
            target: if separate {
                extraction::parent(first).to_owned()
            } else {
                extraction::output_dir(first)
            },
            names: Vec::new(),
            password: None,
            encoding: dispatch::encoding(self.p.zip_encoding),
            batch: Batch {
                mode: if separate {
                    Destination::Separate
                } else {
                    mode
                },
                paths: paths.into(),
                ..Batch::default()
            },
            ..self.request(Op::Extract)
        };
        if prompt {
            self.prompt(req, false, cx);
        } else {
            self.run(req);
        }
    }
    pub fn compress(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(first) = paths.first() else { return };
        let base = first.file_stem().unwrap_or_default().to_string_lossy();
        let target = mzip_core::path::unique_sibling(&first.with_file_name(format!("{base}.zip")));
        self.prompt(
            Request {
                target,
                password: None,
                ..self.request(Op::Create(paths))
            },
            false,
            cx,
        );
    }
    pub fn custom_color(&mut self, cx: &mut Context<Self>) {
        let mut req = self.request(Op::Color);
        req.target = format!("#{:06X}", self.p.custom).into();
        self.prompt(req, false, cx);
    }
    pub fn prompt(&mut self, request: Request, retry: bool, cx: &mut Context<Self>) {
        self.navigation = None;
        let value = TextInput::new(
            if matches!(request.op, Op::Checksum) {
                "粘贴校验值进行比对"
            } else {
                "输入名称或目标路径"
            },
            false,
            cx,
        );
        let secret = TextInput::new("密码", true, cx);
        let text = request.target.to_string_lossy().to_string();
        let format = format_index(&text).unwrap_or(0);
        set(&value, text, cx);
        if !retry {
            set(&secret, request.password.clone().unwrap_or_default(), cx);
        }
        let extract_password = request.needs_extract_password(self.tab());
        self.dialog = Some(Dialog {
            extract_password,
            single_file: matches!(&request.op, Op::Create(inputs)
                if matches!(inputs.as_slice(), [file] if file.is_file())),
            format,
            level: 2,
            overwrite: request.policy,
            solid: false,
            encrypt: false,
            retry,
            pending_focus: true,
            hashes: None,
            request,
            value,
            secret,
            volume: TextInput::new("不分卷", false, cx),
            comment: TextInput::new("可选", false, cx),
        });
        cx.notify();
    }
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.dialog.as_ref() else {
            return;
        };
        let mut req = d.request.clone();
        let value = d.value.read(cx).text();
        if let Some(hashes) = &d.hashes {
            self.message = Some(if value.trim().is_empty() {
                "请粘贴要比对的校验值".to_owned()
            } else if let Some(name) = hashes.matching_algorithm(&value) {
                format!("{name} 校验值一致")
            } else {
                "校验值不匹配，请检查所选文件和输入值".to_owned()
            });
            return;
        }
        let pwd = d.secret.read(cx).text();
        if matches!(req.op, Op::Color) {
            let text = value.trim().trim_start_matches('#');
            if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.message = Some("请输入六位十六进制颜色，例如 #BF4709".into());
                return;
            }
            self.p.custom = u32::from_str_radix(text, 16).unwrap_or_default();
            self.p.accent = 11;
            self.save();
            self.dialog = None;
            return;
        }
        if (d.retry || d.extract_password) && pwd.is_empty() {
            self.message = Some("请输入密码".into());
            return;
        }
        if d.show_password() {
            req.password = (!pwd.is_empty()).then_some(pwd);
        } else if matches!(req.op, Op::Create(_)) {
            req.password = None;
        }
        req.policy = d.overwrite;
        if !d.retry {
            req.target = PathBuf::from(&value);
            if matches!(
                req.op,
                Op::Create(_) | Op::Extract | Op::Transfer(_) | Op::Rename | Op::Folder
            ) && value.trim().is_empty()
            {
                self.message = Some("请填写名称或路径".into());
                return;
            }
            if matches!(req.op, Op::Create(_) | Op::Add(_)) {
                let mut opts = CreateOptions {
                    level: [
                        CompressionLevel::Store,
                        CompressionLevel::Fast,
                        CompressionLevel::Normal,
                        CompressionLevel::Maximum,
                    ][d.level],
                    solid: d.format == 1 && d.solid,
                    encrypt_names: d.format == 1 && d.encrypt,
                    ..CreateOptions::default()
                };
                if opts.encrypt_names && req.password.is_none() {
                    self.message = Some("加密文件名需要密码".into());
                    return;
                }
                let vol = d.volume.read(cx).text();
                if !vol.is_empty() && d.format < 2 {
                    let Some(bytes) = vol
                        .parse::<u64>()
                        .ok()
                        .and_then(|mb| mb.checked_mul(1 << 20))
                        .filter(|&v| v > 0)
                    else {
                        self.message = Some("分卷大小应为正整数，单位 MB".into());
                        return;
                    };
                    opts.volume = Some(bytes);
                }
                let comment = d.comment.read(cx).text();
                if d.format == 0 && !comment.is_empty() {
                    opts.comment = Some(comment);
                }
                if let Op::Create(_) = &req.op {
                    if format_index(&value) != Some(d.format) {
                        self.message = Some("文件后缀和压缩格式不一致".into());
                        return;
                    }
                    if mzip_core::path::archive_output_exists(&req.target, opts.volume.is_some()) {
                        self.message = Some("目标文件已存在，请选择其他文件名".into());
                        return;
                    }
                    if d.format > 1 && req.password.is_some() {
                        self.message = Some("此格式不支持密码".into());
                        return;
                    }
                }
                req.create = opts;
            }
        }
        self.dialog = None;
        if matches!(req.op, Op::Load(_)) {
            self.load(req, cx);
        } else {
            self.run(req);
        }
    }
    pub fn run(&mut self, mut request: Request) {
        if self.task.is_some() {
            return;
        }
        self.drag = None;
        self.navigation = None;
        let progress = Arc::new(Mutex::new(None));
        let shared = progress.clone();
        let ctx = TaskContext::with(
            Arc::new(move |p| {
                if let Ok(mut cell) = shared.lock() {
                    *cell = Some(p.clone());
                }
            }),
            CancelToken::new(),
        );
        let started = *request.batch.started.get_or_insert_with(Instant::now);
        self.task = Some(Job {
            started,
            visible: started.elapsed() >= PROGRESS_DELAY,
            ctx: ctx.clone(),
            progress,
            request: request.clone(),
        });
        let sender = self.tx.clone();
        std::thread::spawn(move || {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| request.run(&ctx)))
                    .unwrap_or_else(|_| Err(error("后台任务异常结束")));
            let _ = sender.send(result);
        });
    }
    pub fn pump(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.drag.is_some() {
            match mzip_platform::drag::outside(self.hwnd) {
                None => self.drag = None,
                Some(true) => {
                    self.drag = None;
                    self.drag_out();
                    cx.notify();
                }
                Some(false) => {}
            }
        }
        let Some(job) = &mut self.task else { return };
        let Ok(output) = self.rx.try_recv() else {
            // Check completion before showing feedback, including after a delayed timer tick.
            if job.started.elapsed() >= PROGRESS_DELAY {
                job.visible = true;
                cx.notify();
            }
            return;
        };
        cx.notify();
        let Some(job) = self.task.take() else { return };
        if job.ctx.cancel_token().is_cancelled()
            && (output.is_err()
                || job.request.batch.index + 1 < job.request.batch.paths.len()
                || matches!(job.request.op, Op::Load(_) | Op::Preview(..)))
        {
            self.message = Some("任务已取消".into());
            return;
        }
        self.finish(job.request, output, cx);
    }
    fn finish(&mut self, request: Request, output: Output, cx: &mut Context<Self>) {
        match output {
            Err(MzipError::WrongPassword | MzipError::PasswordRequired { .. }) => {
                self.prompt(request, true, cx);
            }
            Err(e) if matches!(request.op, Op::Extract) && request.batch.paths.len() > 1 => {
                self.extraction_done(request, Err(e), cx);
            }
            Err(e) => self.message = Some(e.to_string()),
            Ok(Done::Extracted(target, summary)) => {
                self.extraction_done(request, Ok((target, summary)), cx);
            }
            Ok(Done::Hashes(hashes)) => {
                self.prompt(request, false, cx);
                if let Some(d) = self.dialog.as_mut() {
                    d.hashes = Some(hashes);
                }
            }
            Ok(Done::Loaded(mut tab, nav)) => {
                if nav == Navigation::NewTab && !self.tab().path.as_os_str().is_empty() {
                    self.active = self.tabs.len();
                    self.tabs.push(Tab::default());
                }
                let old = &mut self.tabs[self.active];
                let q = if old.path == tab.path {
                    std::mem::take(&mut old.query)
                } else {
                    String::new()
                };
                tab.inherit_history(old, nav);
                tab.filter(q, &self.p);
                self.tabs[self.active] = *tab;
                self.sync_tab(cx);
            }
            Ok(Done::Reload) => self.open(self.tab().path.clone(), false, cx),
            Ok(Done::Created(path)) => {
                if path.exists() {
                    self.open(path, true, cx);
                } else {
                    self.message = Some(format!("分卷压缩完成\n{}", path.display()));
                }
            }
            Ok(Done::Info(text)) => self.message = Some(text),
            Ok(Done::Files(dir, paths, drag)) => {
                self.temps.push(dir);
                if drag {
                    #[cfg(windows)]
                    self.copy_drag(&paths);
                    #[cfg(unix)]
                    self.finish_drag(paths, cx);
                } else if let Some(path) = paths.first() {
                    if backend_for(path).is_some() {
                        self.open(path.clone(), true, cx);
                    } else {
                        self.open_external(path);
                    }
                }
            }
        }
    }
    fn extraction_done(
        &mut self,
        mut request: Request,
        result: Result<(PathBuf, mzip_core::ExtractSummary), MzipError>,
        cx: &mut Context<Self>,
    ) {
        let batch = &mut request.batch;
        let count = batch.paths.len().max(1);
        let mut dest = request.target.clone();
        let mut bytes = 0;
        match result {
            Ok((path, summary)) => {
                dest = path;
                bytes = summary.bytes_written;
                batch.files += summary.files_written;
                batch.skipped += summary.skipped.len();
                if let Some(skip) = summary.skipped.first()
                    && batch.details.len() < 2048
                {
                    let _ = write!(
                        batch.details,
                        "\n{} · 跳过 {} 项 · {} · {}",
                        request.path.display(),
                        summary.skipped.len(),
                        skip.name,
                        skip.reason
                    );
                }
            }
            Err(e) => {
                batch.failures += 1;
                if batch.details.len() < 2048 {
                    let _ = write!(batch.details, "\n{} · {e}", request.path.display());
                }
            }
        }
        batch.index += 1;
        if let Some(next) = batch.paths.get(batch.index) {
            request.path.clone_from(next);
            self.run(request);
            return;
        }
        if count > 1 {
            dest = match batch.mode {
                Destination::Separate | Destination::Exact => request.target,
                _ => extraction::parent(&request.path).to_owned(),
            };
        }
        let clean = batch.failures == 0 && batch.skipped == 0;
        if clean
            && self.p.open_extracted
            && let Err(e) = mzip_platform::sysopen::open_directory(&dest)
        {
            self.message = Some(e);
            return;
        }
        if !self.tab().archive && !self.tab().path.as_os_str().is_empty() {
            self.open(self.tab().path.clone(), false, cx);
        }
        if clean && self.p.silent_extract {
            if self.tab().path.as_os_str().is_empty() {
                cx.quit();
            }
        } else {
            let title = if count == 1 {
                format!("已解压 {} 个文件 · {}", batch.files, format_bytes(bytes))
            } else {
                format!(
                    "共 {count} 个压缩包，失败 {} 个，解压 {} 个文件，跳过 {} 项",
                    batch.failures, batch.files, batch.skipped
                )
            };
            self.message = Some(format!("{title}\n{}{}", dest.display(), batch.details));
        }
    }
    #[cfg(windows)]
    pub fn copy_drag(&mut self, paths: &[PathBuf]) {
        if let Err(e) = mzip_platform::drag::copy_files(self.hwnd, paths) {
            self.message = Some(e.to_string());
        }
    }
    pub fn open_external(&mut self, path: &Path) {
        if let Err(e) = mzip_platform::open_path_with_system_app(path) {
            self.message = Some(e);
        }
    }
    fn primary(
        &self,
        id: &'static str,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let accent = self.c.accent;
        let rgb = accent.to_rgb();
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let light =
            0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b) > 0.179;
        button(
            id,
            Palette {
                hover: accent.opacity(0.88),
                ..self.c
            },
            cx,
            action,
        )
        .min_w(unit(88.))
        .bg(accent)
        .text_color(if light { black() } else { white() })
        .font_weight(FontWeight::MEDIUM)
    }

    fn option(&self, icon: &'static str, label: &'static str, value: impl IntoElement) -> Div {
        row()
            .min_h(unit(34.))
            .gap_2()
            .flex_shrink_0()
            .child(glyph(icon, 16., self.c.muted))
            .child(div().flex_1().child(label))
            .child(value)
    }

    fn modal(&self, symbol: &'static str, title: &str, content: Div, foot: Div) -> Div {
        let c = self.c;
        row()
            .absolute()
            .inset_0()
            .occlude()
            .justify_center()
            .bg(rgba(if c.dark { 0x00000080 } else { 0x10182847 }))
            .child(
                col()
                    .w(unit(510.))
                    .max_w(relative(0.94))
                    .max_h(relative(0.92))
                    .bg(c.card)
                    .rounded(unit(12.))
                    .border_1()
                    .border_color(c.line)
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        row()
                            .px(unit(22.))
                            .pt(unit(19.))
                            .pb(unit(14.))
                            .flex_shrink_0()
                            .gap(unit(10.))
                            .child(
                                row()
                                    .size(unit(32.))
                                    .rounded_lg()
                                    .bg(c.selection)
                                    .justify_center()
                                    .child(glyph(symbol, 20., c.accent)),
                            )
                            .child(
                                div()
                                    .text_size(unit(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .id("modal-body")
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(unit(22.))
                            .pb(unit(18.))
                            .child(content),
                    )
                    .child(
                        // GPUI clips overflow to the rectangular bounds, so round the footer itself.
                        foot.px(unit(22.))
                            .py(unit(13.))
                            .border_t_1()
                            .border_color(c.line)
                            .rounded_b(unit(11.))
                            .bg(c.bg)
                            .flex_shrink_0()
                            .gap_2()
                            .justify_end(),
                    ),
            )
    }
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.popup.take().is_some() {
            return;
        }
        if self.message.take().is_none() {
            self.dialog = None;
        }
        if self.dialog.is_none()
            && self.settings.is_none()
            && self.task.is_none()
            && self.tab().path.as_os_str().is_empty()
        {
            self.open(home(self.p.home), false, cx);
        }
        cx.notify();
    }
    pub fn alert(&self, text: String, cx: &Context<Self>) -> Div {
        self.modal(
            "info",
            "mzip",
            div().child(text),
            row().child(
                self.primary("ok", cx, |s, _, cx| s.dismiss(cx))
                    .child("确定"),
            ),
        )
    }
    pub fn task_overlay(&self, cx: &Context<Self>) -> Div {
        let job = self.task.as_ref().unwrap();
        // Only mutating or extraction tasks block conflicting commands.
        if !job.visible {
            return div().absolute().inset_0().occlude();
        }
        self.progress(cx)
    }
    fn progress(&self, cx: &Context<Self>) -> Div {
        let j = self.task.as_ref().unwrap();
        let paused = j.ctx.pause_token().is_paused();
        let mut status = "正在准备…".into();
        let mut current = String::new();
        let mut percent = 0.;
        if let Ok(cell) = j.progress.lock()
            && let Some(p) = &*cell
        {
            current = p.current.clone().unwrap_or_default();
            status = format!("{} 项  ·  {}", p.entries_done, format_bytes(p.bytes_done));
            let (done, total) = if let Some(total) = p.bytes_total.filter(|&n| n > 0) {
                (p.bytes_done, total)
            } else {
                (p.entries_done, p.entries_total.unwrap_or(0))
            };
            if total > 0 {
                percent = (done as f32 / total as f32).min(1.);
                let _ = write!(status, "  ·  {:.0}%", percent * 100.);
            }
        }
        let c = self.c;
        let batch = &j.request.batch;
        let title = if batch.paths.len() > 1 {
            format!("批量解压   {} / {}", batch.index + 1, batch.paths.len())
        } else {
            j.request.op.title().to_owned()
        };
        self.modal(
            j.request.op.icon(),
            &title,
            col()
                .gap_3()
                .child(div().truncate().child(current))
                .child(
                    div().bg(c.line).h(unit(5.)).rounded_full().child(
                        div()
                            .h_full()
                            .bg(c.accent)
                            .rounded_full()
                            .w(relative(percent)),
                    ),
                )
                .child(status),
            row()
                .when(
                    !matches!(
                        j.request.op,
                        Op::Load(_) | Op::Folder | Op::Rename | Op::Delete
                    ),
                    |r| {
                        r.child(
                            button("pause", c, cx, |s, _, _| {
                                if let Some(j) = &s.task {
                                    let t = j.ctx.pause_token();
                                    if t.is_paused() {
                                        t.resume();
                                    } else {
                                        t.pause();
                                    }
                                }
                            })
                            .child(if paused {
                                "继续"
                            } else {
                                "暂停"
                            }),
                        )
                    },
                )
                .child(
                    button("cancel-job", c, cx, |s, _, _| {
                        if let Some(j) = &s.task {
                            j.ctx.cancel_token().cancel();
                            j.ctx.pause_token().resume();
                        }
                    })
                    .child("取消"),
                ),
        )
    }
    pub fn form(&self, cx: &Context<Self>) -> Div {
        let d = self.dialog.as_ref().unwrap();
        let c = self.c;
        let r = &d.request;
        let mut content = col().gap(unit(12.));
        if let Some(hashes) = &d.hashes {
            content = content.child(
                div()
                    .truncate()
                    .text_color(c.muted)
                    .child(r.path.display().to_string()),
            );
            for (label, value) in hashes.values() {
                let copy = value.to_owned();
                let text = if value.len() > 32 {
                    format!("{}\n{}", &value[..32], &value[32..])
                } else {
                    copy.clone()
                };
                content = content.child(
                    row()
                        .justify_between()
                        .child(
                            col()
                                .child(div().text_color(c.muted).child(label))
                                .child(div().font_family("Consolas").child(text)),
                        )
                        .child(
                            button(label, c, cx, move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })
                            .child(glyph("copy", 15., c.muted))
                            .child("复制"),
                        ),
                );
            }
            return self.modal(
                r.op.icon(),
                r.op.title(),
                content.child(field(&d.value, c)),
                row()
                    .child(button("close-hash", c, cx, |s, _, cx| s.dismiss(cx)).child("关闭"))
                    .child(
                        self.primary("match-hash", cx, |s, _, cx| s.submit(cx))
                            .child("比对"),
                    ),
            );
        }
        if d.retry || !matches!(r.op, Op::Create(_) | Op::Color) {
            let batch = r.batch.paths.len();
            let scope = if batch > 1 {
                format!("{batch} 个压缩包")
            } else if r.names.is_empty() {
                "全部内容".into()
            } else {
                format!("已选 {} 项", r.names.len())
            };
            let filename = r
                .path
                .file_name()
                .unwrap_or(r.path.as_os_str())
                .to_string_lossy()
                .into_owned();
            content = content.child(
                row()
                    .gap_2()
                    .text_size(unit(13.))
                    .text_color(c.muted)
                    .child(glyph(
                        if d.retry || matches!(r.op, Op::Extract) {
                            "file-archive"
                        } else {
                            "file"
                        },
                        16.,
                        c.muted,
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(
                        if matches!(r.op, Op::Extract) || d.retry {
                            filename
                        } else {
                            r.path.display().to_string()
                        },
                    ))
                    .when(!d.retry && matches!(r.op, Op::Extract), |row| {
                        row.child(
                            div()
                                .text_size(unit(12.))
                                .px_2()
                                .py_0p5()
                                .bg(c.bg)
                                .rounded_md()
                                .child(scope),
                        )
                    }),
            );
        }
        if d.retry {
            content = content.child(if r.password.is_some() {
                "密码不正确，请重新输入"
            } else {
                "此压缩包需要密码"
            });
        } else {
            if let Op::Create(files) | Op::Add(files) = &r.op {
                content = content.child(format!("已选择 {} 项", files.len()));
            }
            if let Op::Transfer(moving) = r.op {
                let hint = if moving {
                    "移动成功后会从源包移除所选项"
                } else {
                    "复制后保留源包内容"
                };
                content = content.child(div().text_color(c.muted).text_size(unit(13.)).child(
                    format!(
                        "已选 {} 项 · 请选择另一个 .{} 压缩包，{hint}",
                        r.names.len(),
                        r.transfer_extension()
                    ),
                ));
            }
            if let Op::Delete = r.op {
                content = content.child(format!(
                    "确定删除这 {} 项？{}",
                    r.names.len(),
                    if r.path.is_dir() {
                        "文件将移至回收站。"
                    } else {
                        "此操作会修改原压缩包。"
                    }
                ));
            }
            if matches!(r.op, Op::Color) {
                content = content.child("输入十六进制颜色值，如 #DB550C");
            }
            if matches!(
                r.op,
                Op::Create(_) | Op::Rename | Op::Extract | Op::Transfer(_) | Op::Color | Op::Folder
            ) {
                let label = match r.op {
                    Op::Extract => "解压到",
                    Op::Create(_) => "保存到",
                    Op::Transfer(_) => "目标压缩包",
                    Op::Rename => "新名称",
                    Op::Folder => "文件夹名称",
                    _ => "颜色值",
                };
                content = content.child(
                    col()
                        .gap(unit(6.))
                        .child(
                            div()
                                .text_size(unit(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(label),
                        )
                        .child(row().gap_2().child(field(&d.value, c).flex_1()).when(
                            matches!(r.op, Op::Create(_) | Op::Extract | Op::Transfer(_)),
                            |d| {
                                d.child(
                                    button("browse", c, cx, |s, _, cx| {
                                        let d = s.dialog.as_ref().unwrap();
                                        let mut picker = rfd::FileDialog::new();
                                        let path = PathBuf::from(d.value.read(cx).text());
                                        if let Some(parent) = path.parent() {
                                            picker = picker.set_directory(parent);
                                        }
                                        let selected = match d.request.op {
                                            Op::Create(_) => picker
                                                .set_file_name(
                                                    path.file_name()
                                                        .unwrap_or_default()
                                                        .to_string_lossy(),
                                                )
                                                .save_file(),
                                            Op::Extract => picker.pick_folder(),
                                            Op::Transfer(_) => {
                                                let ext = d.request.transfer_extension();
                                                picker
                                                    .add_filter(format!("{ext} 压缩包"), &[ext])
                                                    .pick_file()
                                            }
                                            _ => picker.pick_file(),
                                        };
                                        if let Some(path) = selected {
                                            set(&d.value, path.display().to_string(), cx);
                                        }
                                    })
                                    .h(unit(34.))
                                    .border_1()
                                    .border_color(c.line)
                                    .child(glyph("folder", 16., c.accent))
                                    .child("浏览"),
                                )
                            },
                        )),
                );
            }
            if matches!(r.op, Op::Create(_)) {
                content = content
                    .child(self.option("file-archive", "压缩格式", self.select(Choice::Format, cx)))
                    .child(self.option(
                        "sliders-horizontal",
                        "压缩级别",
                        self.select(Choice::Level, cx),
                    ));
                if d.format < 2 {
                    content = content.child(self.option(
                        "copy",
                        "分卷大小（MB）",
                        field(&d.volume, c).w(unit(152.)),
                    ));
                }
                if d.format == 0 {
                    content = content.child(self.option(
                        "file-text",
                        "压缩包注释",
                        field(&d.comment, c).w(unit(250.)),
                    ));
                }
                if d.format == 1 {
                    content = content.child(
                        row()
                            .gap_3()
                            .child(
                                button("solid", c, cx, |s, _, _| {
                                    if let Some(d) = &mut s.dialog {
                                        d.solid = !d.solid;
                                    }
                                })
                                .child(if d.solid {
                                    "☑ 固实压缩"
                                } else {
                                    "☐ 固实压缩"
                                }),
                            )
                            .child(
                                button("encrypt", c, cx, |s, _, _| {
                                    if let Some(d) = &mut s.dialog {
                                        d.encrypt = !d.encrypt;
                                    }
                                })
                                .child(if d.encrypt {
                                    "☑ 加密文件名"
                                } else {
                                    "☐ 加密文件名"
                                }),
                            ),
                    );
                }
            }
            if matches!(r.op, Op::Extract) {
                if r.batch.paths.len() > 1 {
                    content = content.child(self.option(
                        "folder-plus",
                        "批量解压方式",
                        self.select(Choice::BatchMode, cx),
                    ));
                }
                content = content.child(self.option(
                    "copy",
                    "遇到同名文件时",
                    self.select(Choice::Overwrite, cx),
                ));
            }
        }
        if d.show_password() {
            let label = if d.retry || matches!(r.op, Op::Extract) {
                "密码"
            } else {
                "密码（可选）"
            };
            content =
                content.child(self.option("lock", label, field(&d.secret, c).w(relative(0.64))));
        }
        let confirm = if d.retry {
            "继续"
        } else {
            match r.op {
                Op::Extract => "解压",
                Op::Create(_) => "压缩",
                Op::Delete => "删除",
                Op::Add(_) => "添加",
                Op::Transfer(true) => "移动",
                Op::Transfer(false) => "复制",
                Op::Folder => "新建",
                Op::Rename => "重命名",
                _ => "确定",
            }
        };
        self.modal(
            if d.retry { "lock" } else { r.op.icon() },
            if d.retry {
                "输入密码"
            } else {
                r.op.title()
            },
            content,
            row()
                .child(
                    button("cancel", c, cx, |s, _, cx| s.dismiss(cx))
                        .min_w(unit(78.))
                        .border_1()
                        .border_color(c.line)
                        .bg(c.card)
                        .child("取消"),
                )
                .child(
                    self.primary("submit", cx, |s, _, cx| s.submit(cx))
                        .child(confirm),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CreateOptions, Done, EXT, Op, Path, PathBuf, Prefs, Request, Tab, TaskContext, fs,
        single_name,
    };
    fn request(path: &Path) -> Request {
        Request {
            op: Op::Load(super::Navigation::Open),
            path: path.to_owned(),
            names: Vec::new(),
            target: PathBuf::new(),
            password: None,
            create: CreateOptions::default(),
            policy: 0,
            keep_dirs: true,
            encoding: super::NameEncoding::Auto,
            batch: super::Batch::default(),
        }
    }
    #[test]
    fn stream_creation_preserves_name_and_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("文档.txt");
        fs::write(&input, "内容").unwrap();
        let inputs = vec![input];
        let zip = tmp.path().join("文档.zip");
        for (i, ext) in EXT.iter().enumerate().skip(super::FIRST_STREAM) {
            let name = super::output_name(&zip.to_string_lossy(), i, &inputs);
            assert_eq!(super::format_index(&name), Some(i));
            assert_eq!(Path::new(&name), tmp.path().join(format!("文档.txt.{ext}")));
            assert_eq!(Path::new(&super::output_name(&name, 0, &inputs)), zip);
            let path = PathBuf::from(name);
            let mut r = request(&path);
            r.target.clone_from(&path);
            r.op = Op::Create(inputs.clone());
            r.run(&TaskContext::new()).unwrap();
            let tab = Tab::load(path, None, super::NameEncoding::Auto).unwrap();
            assert_eq!(tab.files[0].name, "文档.txt");
        }
    }
    #[test]
    fn create_list_test_and_extract_selected() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("文档.txt");
        let b = tmp.path().join("other.txt");
        fs::write(&a, "保留").unwrap();
        fs::write(&b, "跳过").unwrap();
        for &ext in &EXT[..super::FIRST_STREAM] {
            let path = tmp.path().join(format!("sample.{ext}"));
            let ctx = TaskContext::new();
            let mut r = request(&path);
            r.target.clone_from(&path);
            r.op = Op::Create(vec![a.clone(), b.clone()]);
            r.run(&ctx).unwrap();
            let mut tab = Tab::load(path, None, super::NameEncoding::Auto).unwrap();
            tab.filter("文档".into(), &Prefs::default());
            assert_eq!(tab.rows.len(), 1);
            r.op = Op::Test;
            r.run(&ctx).unwrap();
            r.op = Op::Extract;
            r.names = vec!["文档.txt".into()];
            r.target = tmp.path().join(ext);
            r.run(&ctx).unwrap();
            assert_eq!(
                fs::read_to_string(r.target.join("文档.txt")).unwrap(),
                "保留"
            );
            assert!(!r.target.join("other.txt").exists());
        }
    }
    #[test]
    fn password_depends_on_selected_entries_and_loaded_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("sample.txt");
        fs::write(&file, "example").unwrap();
        let mut r = request(&tmp.path().join("sample.zip"));
        r.target = r.path.clone();
        r.op = Op::Create(vec![file]);
        r.run(&TaskContext::new()).unwrap();
        let mut tab = Tab::load(r.path.clone(), None, r.encoding).unwrap();
        r.op = Op::Extract;
        assert!(!r.needs_extract_password(&tab));
        let mut locked = tab.files[0].clone();
        locked.is_encrypted = true;
        locked.name = "docs/locked.txt".into();
        tab.files.push(locked);
        assert!(r.needs_extract_password(&tab));
        r.names = vec!["sample.txt".into()];
        assert!(!r.needs_extract_password(&tab));
        r.names = vec!["docs".into()];
        assert!(r.needs_extract_password(&tab));
        r.password = Some("example".into());
        assert!(!r.needs_extract_password(&tab));
        r.password = None;
        r.batch.paths = vec![r.path.clone(), tmp.path().join("second.zip")].into();
        assert!(!r.needs_extract_password(&tab));
        r.batch.paths = std::sync::Arc::default();
        r.path = tmp.path().join("another.zip");
        assert!(!r.needs_extract_password(&tab));
    }

    #[test]
    fn transfer_target_must_be_another_existing_archive_of_the_same_type() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("a.7z");
        fs::write(&src, b"").unwrap();
        let mut req = request(&src);
        req.op = Op::Transfer(true);
        for name in ["a.7z", "b.zip", "b.7z.001"] {
            req.target = tmp.path().join(name);
            fs::write(&req.target, b"").unwrap();
            assert!(req.validate_transfer().is_err());
        }
        req.target = tmp.path().join("b.7Z");
        assert!(req.validate_transfer().is_err());
        fs::write(&req.target, b"").unwrap();
        req.validate_transfer().unwrap();
    }
    #[test]
    fn unsafe_rename_rejected() {
        for raw in ["", "..", "../out", "a/b", r"a\b", "C:/a"] {
            assert!(single_name(Path::new(raw)).is_err());
        }
        single_name(Path::new("新文件名.txt")).unwrap();
    }
    #[test]
    fn preview_workspace_is_scoped() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("data.txt");
        fs::write(&a, "preview").unwrap();
        let path = tmp.path().join("preview.zip");
        let mut r = request(&path);
        let ctx = TaskContext::new();
        r.target = path;
        r.op = Op::Create(vec![a]);
        r.run(&ctx).unwrap();
        r.names = vec!["data.txt".into()];
        r.op = Op::Preview(false, tmp.path().to_owned());
        let Done::Files(dir, files, false) = r.run(&ctx).unwrap() else {
            panic!()
        };
        assert!(files[0].starts_with(dir.path()));
        assert_eq!(fs::read_to_string(&files[0]).unwrap(), "preview");
        drop(dir);
        assert!(!files[0].exists());
        r.names = vec!["../outside".into()];
        assert!(r.run(&ctx).is_err());
    }
}
