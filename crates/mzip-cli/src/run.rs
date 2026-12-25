//! 命令执行：校验输入并分派到格式后端与平台集成。
//!
//! 压缩任务直接调用内置格式后端；平台子命令通过
//! [`mzip_platform::current()`] 调用系统集成接口。
//! 全程不启动任何外部压缩程序。

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use mzip_core::backend::ArchiveBackend;
use mzip_core::options::{CreateOptions, ExtractOptions};
use mzip_core::progress::TaskContext;
use mzip_core::{ArchiveFormat, MzipError};
use mzip_platform::{
    ChangePlan, ContextMenuOptions, FileAssociation, PlatformError, SystemIntegration,
    UninstallRegistration, default_archive_extensions,
};

use crate::args::{Cli, Command, CompressArgs, PlatformCommand};

/// 命令执行错误。
#[derive(Debug)]
pub(crate) enum CliError {
    /// 压缩任务层错误（mzip-core 错误模型）。
    Task(MzipError),
    /// 平台集成错误。
    Platform(PlatformError),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Task(err) => write!(f, "{err}"),
            Self::Platform(err) => write!(f, "{err}"),
        }
    }
}

impl From<MzipError> for CliError {
    fn from(err: MzipError) -> Self {
        Self::Task(err)
    }
}

impl From<PlatformError> for CliError {
    fn from(err: PlatformError) -> Self {
        Self::Platform(err)
    }
}

trait UiLauncher {
    fn launch(&self, args: &[OsString]) -> Result<(), PlatformError>;
}

struct SiblingUiLauncher;

impl UiLauncher for SiblingUiLauncher {
    fn launch(&self, args: &[OsString]) -> Result<(), PlatformError> {
        let cli = std::env::current_exe().map_err(|source| PlatformError::Io {
            context: "无法定位 mzip 命令行程序".to_owned(),
            source,
        })?;
        let ui = sibling_ui_path(&cli);
        if !ui.is_file() {
            return Err(PlatformError::Io {
                context: format!("找不到同目录界面程序：{}", ui.display()),
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "缺少 mzip 界面程序"),
            });
        }
        std::process::Command::new(&ui)
            .args(args)
            .spawn()
            .map_err(|source| PlatformError::Io {
                context: format!("启动 mzip 界面失败：{}", ui.display()),
                source,
            })?;
        mzip_platform::logging::log(
            mzip_platform::logging::Level::Info,
            &format!("已转交界面程序 {}（{} 个参数）", ui.display(), args.len()),
        );
        Ok(())
    }
}

fn sibling_ui_path(cli_exe: &Path) -> PathBuf {
    cli_exe.with_file_name(format!("mzip-ui{}", std::env::consts::EXE_SUFFIX))
}

/// 执行命令。
///
/// # Errors
/// 输入校验失败、平台集成失败或能力尚未接入。
pub(crate) fn run(cli: Cli) -> Result<(), CliError> {
    run_with_launcher(cli, &SiblingUiLauncher)
}

fn run_with_launcher(cli: Cli, launcher: &dyn UiLauncher) -> Result<(), CliError> {
    match cli.command {
        Command::Help => {
            print!("{}", crate::args::usage());
            Ok(())
        }
        Command::Version => {
            println!("mzip {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Open { archives } => run_open(&archives, launcher),
        Command::Extract {
            password_stdin,
            archive,
            dest,
            overwrite,
        } => run_extract(&archive, &dest, overwrite, password_stdin, launcher),
        Command::Compress(args) => run_compress(&args, launcher),
        Command::Test {
            archive,
            password_stdin,
        } => run_test(&archive, password_stdin),
        Command::Platform(command) => run_platform(command, mzip_platform::current()),
    }
}

fn run_open(archives: &[PathBuf], launcher: &dyn UiLauncher) -> Result<(), CliError> {
    for archive in archives {
        ensure_archive(archive)?;
        launcher.launch(&[OsString::from("--open"), archive.as_os_str().to_owned()])?;
    }
    Ok(())
}

fn run_compress(args: &CompressArgs, launcher: &dyn UiLauncher) -> Result<(), CliError> {
    for input in &args.inputs {
        if !input.exists() {
            return Err(CliError::Task(MzipError::not_found(input)));
        }
    }
    if args.dialog {
        let mut ui_args = Vec::with_capacity(args.inputs.len() + 1);
        ui_args.push(OsString::from("--compress-dialog"));
        ui_args.extend(args.inputs.iter().map(|path| path.as_os_str().to_owned()));
        launcher.launch(&ui_args)?;
        return Ok(());
    }
    let detected = args.output.as_deref().and_then(ArchiveFormat::detect);
    let format = args.format.or(detected).unwrap_or(ArchiveFormat::Zip);
    let output = args
        .output
        .clone()
        .unwrap_or_else(|| derive_output_path(&args.inputs[0], format));
    if let Some(read_only) = ArchiveFormat::detect(&output).filter(|f| !f.capabilities().can_create)
    {
        return Err(
            MzipError::UnsupportedFeature(format!("创建 {read_only}（仅支持读取）")).into(),
        );
    }
    if detected.is_some_and(|ext| ext != format) {
        return Err(MzipError::UnsupportedFeature("输出扩展名与压缩格式不一致".into()).into());
    }
    if let Ok(dest) = output.canonicalize() {
        if args
            .inputs
            .iter()
            .any(|p| p.canonicalize().as_ref().ok() == Some(&dest))
        {
            return Err(MzipError::UnsupportedFeature("输出文件不能覆盖输入文件".into()).into());
        }
    }
    let backend = backend_for(format);
    let options = CreateOptions {
        level: args.level,
        overwrite: mzip_core::OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend.create(&output, &args.inputs, &options, &TaskContext::new())?;
    println!("已创建 {}", output.display());
    Ok(())
}

fn read_password(requested: bool) -> Result<Option<String>, MzipError> {
    if !requested {
        return Ok(None);
    }
    let mut password = String::new();
    std::io::stdin()
        .read_line(&mut password)
        .map_err(|e| MzipError::io("读取密码失败", e))?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    Ok((!password.is_empty()).then_some(password))
}

fn run_extract(
    archive: &Path,
    dest: &crate::args::ExtractDestination,
    overwrite: mzip_core::OverwritePolicy,
    password_stdin: bool,
    launcher: &dyn UiLauncher,
) -> Result<(), CliError> {
    let format = ensure_archive(archive)?;
    if matches!(dest, crate::args::ExtractDestination::PickInUi) {
        launcher.launch(&[
            OsString::from("--extract-pick-dest"),
            archive.as_os_str().to_owned(),
        ])?;
        return Ok(());
    }
    let target = match dest {
        crate::args::ExtractDestination::SameNameFolder => mzip_core::path::output_dir(archive),
        crate::args::ExtractDestination::Here => archive
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        crate::args::ExtractDestination::Dir(path) => path.clone(),
        crate::args::ExtractDestination::PickInUi => {
            unreachable!("PickInUi 已在解压目标计算前转交界面")
        }
    };
    let options = ExtractOptions {
        password: read_password(password_stdin)?,
        overwrite,
        ..ExtractOptions::default()
    };
    let summary = backend_for(format).extract(archive, &target, &options, &TaskContext::new())?;
    println!(
        "已解压到 {}（{} 个文件，{} 字节，跳过 {} 个条目）",
        target.display(),
        summary.files_written,
        summary.bytes_written,
        summary.skipped.len()
    );
    Ok(())
}

fn run_test(archive: &Path, password_stdin: bool) -> Result<(), CliError> {
    let format = ensure_archive(archive)?;
    backend_for(format).test_with_password(
        archive,
        read_password(password_stdin)?.as_deref(),
        &TaskContext::new(),
    )?;
    if format == ArchiveFormat::Iso {
        println!(
            "镜像目录与文件数据可读（未校验文件内容散列）：{}",
            archive.display()
        );
    } else {
        println!("完整性检查通过：{}", archive.display());
    }
    Ok(())
}

fn backend_for(format: ArchiveFormat) -> &'static dyn ArchiveBackend {
    match format {
        ArchiveFormat::Iso => &mzip_format_readonly::ReadOnlyBackend::Iso,
        ArchiveFormat::Rar => &mzip_format_readonly::ReadOnlyBackend::Rar,
        ArchiveFormat::Zip => &mzip_format_zip::ZipBackend,
        ArchiveFormat::SevenZ => &mzip_format_7z::SevenZBackend,
        // TAR 后端按文件扩展名（含 .tar.gz/.tgz 等组合流）自选编码器
        ArchiveFormat::Tar => &mzip_format_tar::TarBackend,
        ArchiveFormat::Gz => &mzip_format_tar::GzBackend,
        ArchiveFormat::Bz2 => &mzip_format_tar::Bz2Backend,
        ArchiveFormat::Xz => &mzip_format_tar::XzBackend,
        ArchiveFormat::Zstd => &mzip_format_tar::ZstdBackend,
        ArchiveFormat::Lz4 => &mzip_format_tar::Lz4Backend,
    }
}

fn derive_output_path(input: &Path, format: ArchiveFormat) -> PathBuf {
    let mut output = input.to_path_buf();
    if matches!(
        format,
        ArchiveFormat::Gz
            | ArchiveFormat::Bz2
            | ArchiveFormat::Xz
            | ArchiveFormat::Zstd
            | ArchiveFormat::Lz4
    ) {
        output.as_mut_os_string().push(".");
        output.as_mut_os_string().push(format.extensions()[0]);
    } else {
        output.set_extension(format.extensions()[0]);
    }
    output
}

/// 校验路径存在且扩展名可识别为 mzip 支持的压缩格式。
fn ensure_archive(path: &Path) -> Result<ArchiveFormat, CliError> {
    if !path.exists() {
        return Err(CliError::Task(MzipError::not_found(path)));
    }
    ArchiveFormat::detect(path).ok_or_else(|| {
        CliError::Task(MzipError::UnsupportedFormat(format!(
            "无法识别 {} 的压缩格式（支持 zip/7z/tar/gz/bz2/xz/iso/udf/rar）",
            path.display()
        )))
    })
}

fn run_platform(
    command: PlatformCommand,
    integration: &dyn SystemIntegration,
) -> Result<(), CliError> {
    match command {
        PlatformCommand::Status => {
            println!("平台：{}", integration.platform_name());
            let menu = integration.context_menu_registered()?;
            println!("右键菜单：{}", registered_text(menu));
            let associated = integration.file_association_registered("zip")?;
            println!("zip 文件关联：{}", registered_text(associated));
            Ok(())
        }
        PlatformCommand::RegisterMenu {
            machine_wide,
            dry_run,
        } => {
            let mut options = ContextMenuOptions {
                machine_wide,
                ..ContextMenuOptions::default()
            };
            if !machine_wide {
                options.actions = mzip_platform::config::load().visible_actions();
                options.sync_visibility = true;
            }
            let plan = integration.register_context_menu(&options, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::UnregisterMenu {
            machine_wide,
            dry_run,
        } => {
            let plan = integration.unregister_context_menu(machine_wide, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::RegisterAssociations {
            extensions,
            become_default,
            machine_wide,
            dry_run,
        } => {
            let associations = extensions
                .iter()
                .map(|ext| FileAssociation::from_extension(ext, become_default))
                .collect::<Result<Vec<_>, PlatformError>>()?;
            let plan =
                integration.register_file_associations(&associations, machine_wide, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::UnregisterAssociations {
            extensions,
            machine_wide,
            dry_run,
        } => {
            let plan =
                integration.unregister_file_associations(&extensions, machine_wide, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::RegisterUninstall {
            machine_wide,
            dry_run,
        } => {
            let registration = default_uninstall_registration(machine_wide)?;
            let plan = integration.register_uninstall_entry(&registration, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::UnregisterUninstall {
            machine_wide,
            dry_run,
        } => {
            let plan = integration.unregister_uninstall_entry(machine_wide, dry_run)?;
            print_plan(&plan);
            Ok(())
        }
        PlatformCommand::UnregisterAll {
            machine_wide,
            dry_run,
        } => {
            let mut combined = ChangePlan::new("移除 mzip 全部系统集成");
            combined.extend_plan(integration.unregister_context_menu(machine_wide, dry_run)?);
            combined.extend_plan(integration.unregister_file_associations(
                &default_archive_extensions(),
                machine_wide,
                dry_run,
            )?);
            combined.extend_plan(integration.unregister_uninstall_entry(machine_wide, dry_run)?);
            print_plan(&combined);
            Ok(())
        }
    }
}

fn registered_text(registered: bool) -> &'static str {
    if registered { "已注册" } else { "未注册" }
}

fn print_plan(plan: &ChangePlan) {
    println!("计划：{}", plan.description);
    for line in plan.render().lines() {
        println!("  {line}");
    }
}

fn default_uninstall_registration(machine_wide: bool) -> Result<UninstallRegistration, CliError> {
    let exe = std::env::current_exe().map_err(|source| {
        CliError::Platform(PlatformError::Io {
            context: "无法定位当前可执行文件".to_string(),
            source,
        })
    })?;
    let machine_flag = if machine_wide { " --machine" } else { "" };
    Ok(UninstallRegistration {
        display_name: "mzip".to_string(),
        display_version: env!("CARGO_PKG_VERSION").to_string(),
        publisher: "mzip 项目".to_string(),
        install_location: exe.parent().map(Path::to_path_buf).unwrap_or_default(),
        uninstall_command: format!(
            "\"{}\" platform unregister-all{machine_flag}",
            exe.display()
        ),
        machine_wide,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Command as CliCommand;
    use crate::args::ExtractDestination;

    fn cli(command: CliCommand) -> Cli {
        Cli { command }
    }

    #[derive(Default)]
    struct RecordingUiLauncher {
        calls: std::sync::Mutex<Vec<Vec<OsString>>>,
    }

    impl UiLauncher for RecordingUiLauncher {
        fn launch(&self, args: &[OsString]) -> Result<(), PlatformError> {
            self.calls.lock().expect("记录锁可用").push(args.to_vec());
            Ok(())
        }
    }

    #[cfg(windows)]
    #[derive(Default)]
    struct RecordingIntegration {
        calls: std::sync::Mutex<Vec<String>>,
    }

    #[cfg(windows)]
    impl RecordingIntegration {
        fn record(&self, call: String) -> ChangePlan {
            self.calls.lock().expect("记录锁可用").push(call.clone());
            ChangePlan::new(call)
        }
    }

    #[cfg(windows)]
    impl SystemIntegration for RecordingIntegration {
        fn platform_name(&self) -> &'static str {
            "test"
        }

        fn register_context_menu(
            &self,
            options: &ContextMenuOptions,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            Ok(self.record(format!("register-menu:{}:{dry_run}", options.machine_wide)))
        }

        fn unregister_context_menu(
            &self,
            machine_wide: bool,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            Ok(self.record(format!("unregister-menu:{machine_wide}:{dry_run}")))
        }

        fn register_file_associations(
            &self,
            associations: &[FileAssociation],
            machine_wide: bool,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            let extensions = associations
                .iter()
                .map(|association| association.extension.as_str())
                .collect::<Vec<_>>()
                .join(",");
            Ok(self.record(format!(
                "register-associations:{extensions}:{machine_wide}:{dry_run}"
            )))
        }

        fn unregister_file_associations(
            &self,
            extensions: &[String],
            machine_wide: bool,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            Ok(self.record(format!(
                "unregister-associations:{}:{machine_wide}:{dry_run}",
                extensions.join(",")
            )))
        }

        fn register_uninstall_entry(
            &self,
            registration: &UninstallRegistration,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            Ok(self.record(format!(
                "register-uninstall:{}:{dry_run}",
                registration.machine_wide
            )))
        }

        fn unregister_uninstall_entry(
            &self,
            machine_wide: bool,
            dry_run: bool,
        ) -> Result<ChangePlan, PlatformError> {
            Ok(self.record(format!("unregister-uninstall:{machine_wide}:{dry_run}")))
        }

        fn context_menu_registered(&self) -> Result<bool, PlatformError> {
            Ok(false)
        }

        fn file_association_registered(&self, _extension: &str) -> Result<bool, PlatformError> {
            Ok(false)
        }
    }

    #[test]
    fn missing_inputs_report_not_found() {
        let missing = PathBuf::from("definitely-missing-archive.zip");
        let err = run(cli(CliCommand::Open {
            archives: vec![missing.clone()],
        }))
        .expect_err("应当报错");
        assert!(matches!(err, CliError::Task(MzipError::NotFound { .. })));

        let err = run(cli(CliCommand::Extract {
            password_stdin: false,
            archive: missing.clone(),
            dest: ExtractDestination::SameNameFolder,
            overwrite: mzip_core::OverwritePolicy::Ask,
        }))
        .expect_err("应当报错");
        assert!(matches!(err, CliError::Task(MzipError::NotFound { .. })));

        let err = run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![missing],
            output: None,
            format: None,
            level: mzip_core::CompressionLevel::Normal,
            dialog: false,
        })))
        .expect_err("应当报错");
        assert!(matches!(err, CliError::Task(MzipError::NotFound { .. })));
    }

    #[test]
    fn unknown_extension_is_rejected_before_dispatch() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let plain = dir.path().join("notes.txt");
        std::fs::write(&plain, b"data").expect("写入文件");
        let err = run(cli(CliCommand::Open {
            archives: vec![plain],
        }))
        .expect_err("应当报错");
        assert!(matches!(
            err,
            CliError::Task(MzipError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn valid_archive_can_be_opened_from_cli() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let archive = dir.path().join("样本.zip");
        mzip_format_zip::ZipBackend
            .create(
                &archive,
                &[],
                &mzip_core::CreateOptions {
                    overwrite: mzip_core::OverwritePolicy::Overwrite,
                    ..mzip_core::CreateOptions::default()
                },
                &mzip_core::TaskContext::new(),
            )
            .expect("创建空压缩包");
        let launcher = RecordingUiLauncher::default();
        run_with_launcher(
            cli(CliCommand::Open {
                archives: vec![archive.clone()],
            }),
            &launcher,
        )
        .expect("CLI 可以转交压缩包");
        assert_eq!(
            *launcher.calls.lock().expect("记录锁可用"),
            [vec![OsString::from("--open"), archive.into_os_string()]]
        );
    }

    #[test]
    fn read_only_output_is_never_replaced_with_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        for ext in ["iso", "udf", "rar"] {
            let path = dir.path().join(format!("existing.{ext}"));
            std::fs::write(&path, b"old").unwrap();
            let args = CompressArgs {
                inputs: vec![std::env::current_exe().unwrap()],
                output: Some(path.clone()),
                format: None,
                level: mzip_core::CompressionLevel::Store,
                dialog: false,
            };
            assert!(matches!(
                run(cli(CliCommand::Compress(args))),
                Err(CliError::Task(MzipError::UnsupportedFeature(_)))
            ));
            assert_eq!(std::fs::read(path).unwrap(), b"old");
        }
    }

    #[test]
    fn output_extension_selects_stream_or_tar() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("sample.txt");
        std::fs::write(&input, b"example").unwrap();
        for ext in ["zst", "lz4", "tar.zst", "tar.lz4", "tzst"] {
            let output = dir.path().join(format!("out.{ext}"));
            let args = CompressArgs {
                inputs: vec![input.clone()],
                output: Some(output.clone()),
                format: None,
                level: mzip_core::CompressionLevel::Fast,
                dialog: false,
            };
            run(cli(CliCommand::Compress(args))).unwrap();
            let backend = backend_for(ArchiveFormat::detect(&output).unwrap());
            backend.test(&output, &TaskContext::new()).unwrap();
            let entries = backend.list(&output).unwrap();
            assert_eq!(
                entries[0].name,
                if matches!(ext, "zst" | "lz4") {
                    "out"
                } else {
                    "sample.txt"
                }
            );
        }
        assert_eq!(
            derive_output_path(&input, ArchiveFormat::Zstd),
            dir.path().join("sample.txt.zst")
        );
    }

    #[test]
    fn mismatched_format_and_input_replacement_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.zst");
        let other = dir.path().join("existing.lz4");
        for path in [&input, &other] {
            std::fs::write(path, b"original").unwrap();
            let args = CompressArgs {
                inputs: vec![input.clone()],
                output: Some(path.clone()),
                format: Some(ArchiveFormat::Zstd),
                level: mzip_core::CompressionLevel::Normal,
                dialog: false,
            };
            assert!(matches!(
                run(cli(CliCommand::Compress(args))),
                Err(CliError::Task(MzipError::UnsupportedFeature(_)))
            ));
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
    }

    #[test]
    fn compress_validates_format_capability() {
        let input = std::env::current_exe().expect("测试二进制一定存在");
        let dir = tempfile::tempdir().expect("创建临时目录");
        let sevenz_output = dir.path().join("sample.7z");
        run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![input.clone()],
            output: Some(sevenz_output.clone()),
            format: Some(ArchiveFormat::SevenZ),
            level: mzip_core::CompressionLevel::Normal,
            dialog: false,
        })))
        .expect("7z 创建已接入");
        assert!(sevenz_output.is_file());

        let output = dir.path().join("sample.zip");
        run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![input],
            output: Some(output.clone()),
            format: None,
            level: mzip_core::CompressionLevel::Store,
            dialog: false,
        })))
        .expect("ZIP 创建已接入");
        assert!(output.is_file());
    }

    #[test]
    fn cli_round_trips_chinese_spaces_parentheses_and_multiple_dots() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let input = dir.path().join("中文 空格(版本).final.txt");
        let archive = dir.path().join("输出 包(版本).backup.final.zip");
        let target = dir.path().join("解压 目标(版本)");
        std::fs::write(&input, "特殊路径内容").expect("写入输入文件");

        run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![input.clone()],
            output: Some(archive.clone()),
            format: Some(ArchiveFormat::Zip),
            level: mzip_core::CompressionLevel::Normal,
            dialog: false,
        })))
        .expect("特殊路径压缩成功");
        run(cli(CliCommand::Extract {
            password_stdin: false,
            archive,
            dest: ExtractDestination::Dir(target.clone()),
            overwrite: mzip_core::OverwritePolicy::Overwrite,
        }))
        .expect("特殊路径解压成功");
        assert_eq!(
            std::fs::read_to_string(target.join("中文 空格(版本).final.txt"))
                .expect("读取解压文件"),
            "特殊路径内容"
        );
    }

    #[test]
    fn compress_tar_family_and_gz_roundtrip() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let input = dir.path().join("样本.txt");
        std::fs::write(&input, "tar 与单流内容 hello\n").expect("写入文件");

        // 组合流：-f tar + out.tar.gz
        let tar_archive = dir.path().join("out.tar.gz");
        run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![input.clone()],
            output: Some(tar_archive.clone()),
            format: Some(ArchiveFormat::Tar),
            level: mzip_core::CompressionLevel::Normal,
            dialog: false,
        })))
        .expect("tar.gz 创建已接入");
        assert!(tar_archive.is_file());

        let tar_out = dir.path().join("tar-out");
        run(cli(CliCommand::Extract {
            password_stdin: false,
            archive: tar_archive,
            dest: ExtractDestination::Dir(tar_out.clone()),
            overwrite: mzip_core::OverwritePolicy::Overwrite,
        }))
        .expect("tar.gz 解压已接入");
        assert!(tar_out.join("样本.txt").is_file());

        // 单流：-f gz（输出按输入派生为 样本.txt.gz）
        let gz_archive = dir.path().join("流.gz");
        run(cli(CliCommand::Compress(CompressArgs {
            inputs: vec![input],
            output: Some(gz_archive.clone()),
            format: Some(ArchiveFormat::Gz),
            level: mzip_core::CompressionLevel::Fast,
            dialog: false,
        })))
        .expect("gz 单流创建已接入");
        let gz_out = dir.path().join("gz-out");
        run(cli(CliCommand::Extract {
            password_stdin: false,
            archive: gz_archive.clone(),
            dest: ExtractDestination::Dir(gz_out.clone()),
            overwrite: mzip_core::OverwritePolicy::Overwrite,
        }))
        .expect("gz 单流解压已接入");
        assert_eq!(
            std::fs::read(gz_out.join("流")).expect("解出单条目"),
            "tar 与单流内容 hello\n".as_bytes()
        );
        run(cli(CliCommand::Test {
            password_stdin: false,
            archive: gz_archive,
        }))
        .expect("gz 完整性测试已接入");
    }

    #[test]
    fn dialog_commands_forward_special_paths_to_ui() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let input = dir.path().join("中文 空格(版本).final.txt");
        std::fs::write(&input, b"dialog").expect("写入输入文件");
        let archive = dir.path().join("中文 空格(版本).archive.zip");
        mzip_format_zip::ZipBackend
            .create(
                &archive,
                &[],
                &mzip_core::CreateOptions {
                    overwrite: mzip_core::OverwritePolicy::Overwrite,
                    ..mzip_core::CreateOptions::default()
                },
                &mzip_core::TaskContext::new(),
            )
            .expect("创建空压缩包");
        let launcher = RecordingUiLauncher::default();

        run_with_launcher(
            cli(CliCommand::Compress(CompressArgs {
                inputs: vec![input.clone()],
                output: None,
                format: None,
                level: mzip_core::CompressionLevel::Normal,
                dialog: true,
            })),
            &launcher,
        )
        .expect("压缩对话框转交成功");
        run_with_launcher(
            cli(CliCommand::Extract {
                password_stdin: false,
                archive: archive.clone(),
                dest: ExtractDestination::PickInUi,
                overwrite: mzip_core::OverwritePolicy::Ask,
            }),
            &launcher,
        )
        .expect("解压目录选择转交成功");

        assert_eq!(
            *launcher.calls.lock().expect("记录锁可用"),
            [
                vec![OsString::from("--compress-dialog"), input.into_os_string()],
                vec![
                    OsString::from("--extract-pick-dest"),
                    archive.into_os_string(),
                ],
            ]
        );
    }

    #[test]
    fn installed_cli_resolves_sibling_ui_with_spaces() {
        let dir = Path::new("App Folder").join("bin");
        let (cli, ui) = if cfg!(windows) {
            ("mzip.exe", "mzip-ui.exe")
        } else {
            ("mzip", "mzip-ui")
        };
        assert_eq!(sibling_ui_path(&dir.join(cli)), dir.join(ui));
    }

    #[test]
    fn associate_rejects_unknown_extension() {
        let err = run(cli(CliCommand::Platform(
            PlatformCommand::RegisterAssociations {
                extensions: vec!["unknown".to_string()],
                become_default: false,
                machine_wide: false,
                dry_run: true,
            },
        )))
        .expect_err("unknown 不是 mzip 已知格式");
        assert!(err.to_string().contains("不支持的扩展名"));
    }

    #[cfg(windows)]
    #[test]
    fn register_menu_dry_run_succeeds_on_windows() {
        run(cli(CliCommand::Platform(PlatformCommand::RegisterMenu {
            machine_wide: false,
            dry_run: true,
        })))
        .expect("dry-run 应当成功");
        run(cli(CliCommand::Platform(PlatformCommand::UnregisterAll {
            machine_wide: false,
            dry_run: true,
        })))
        .expect("dry-run 应当成功");
    }

    #[cfg(windows)]
    #[test]
    fn register_menu_and_unregister_all_use_injected_integration() {
        let integration = RecordingIntegration::default();
        run_platform(
            PlatformCommand::RegisterMenu {
                machine_wide: false,
                dry_run: false,
            },
            &integration,
        )
        .expect("注册命令分派成功");
        run_platform(
            PlatformCommand::UnregisterAll {
                machine_wide: false,
                dry_run: false,
            },
            &integration,
        )
        .expect("完整注销命令分派成功");

        assert_eq!(
            *integration.calls.lock().expect("记录锁可用"),
            [
                "register-menu:false:false",
                "unregister-menu:false:false",
                "unregister-associations:zip,7z,tar,gz,bz2,xz,zst,zstd,lz4,tgz,tbz,tbz2,txz,tzst,iso,udf,rar:false:false",
                "unregister-uninstall:false:false",
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_menu_supports_user_scope_only() {
        run(cli(CliCommand::Platform(PlatformCommand::RegisterMenu {
            machine_wide: false,
            dry_run: true,
        })))
        .expect("允许预览用户级菜单注册");
        let err = run(cli(CliCommand::Platform(PlatformCommand::RegisterMenu {
            machine_wide: true,
            dry_run: true,
        })))
        .expect_err("拒绝修改系统菜单");
        assert!(matches!(
            err,
            CliError::Platform(PlatformError::UnsupportedPlatform { .. })
        ));
    }
}
