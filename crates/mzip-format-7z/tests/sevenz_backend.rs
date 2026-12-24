//! mzip-format-7z 集成测试。
//!
//! 样本归档用 sevenz-rust2 自带的压缩工具生成（round-trip），
//! 恶意路径样本用低层 `SevenZWriter::push_archive_entry` 手工构造。
//! 与官方 7-Zip 生成的交叉验证样本在 P1 补充（见 docs/压缩核心选型.md）。

use std::fs;
use std::path::Path;
use std::sync::Arc;

use mzip_core::backend::ArchiveBackend;
use mzip_core::options::{ExtractOptions, OverwritePolicy, SafetyLimits};
use mzip_core::progress::{CancelToken, Progress, ProgressSink, TaskContext};
use mzip_core::{ArchiveFormat, MzipError};
use mzip_format_7z::SevenZBackend;
use sevenz_rust2::{ArchiveWriter, Password};

const BACKEND: SevenZBackend = SevenZBackend;

/// 生成测试样本：目录 + 中文文件 + 空文件 + 二进制文件。
fn fixture(dir: &Path) -> (std::path::PathBuf, Vec<u8>, Vec<u8>) {
    let src = dir.join("src");
    fs::create_dir_all(src.join("子目录")).unwrap();
    fs::write(src.join("说明.txt"), "mzip 7z 测试内容").unwrap();
    fs::write(src.join("子目录/空文件.bin"), b"").unwrap();
    let binary: Vec<u8> = (0..1024u16).map(|i| (i % 251) as u8).collect();
    fs::write(src.join("子目录/数据.bin"), &binary).unwrap();

    let archive = dir.join("样本.7z");
    sevenz_rust2::compress_to_path(&src, &archive).unwrap();
    (archive, "mzip 7z 测试内容".as_bytes().to_vec(), binary)
}

fn default_options() -> ExtractOptions {
    ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        ..ExtractOptions::default()
    }
}

#[test]
fn list_reports_entries_with_directory_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());

    let entries = BACKEND.list(&archive).unwrap();
    assert_eq!(BACKEND.format(), ArchiveFormat::SevenZ);

    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"说明.txt"), "names: {names:?}");
    assert!(
        names
            .iter()
            .any(|n| n.ends_with('/') && n.contains("子目录")),
        "目录条目应以 / 结尾: {names:?}"
    );
    let data = entries
        .iter()
        .find(|e| e.name.ends_with("数据.bin"))
        .expect("数据.bin 存在");
    assert_eq!(data.size, 1024);
    assert!(data.crc32.is_some());
    assert!(data.modified.is_some());
}

#[test]
fn extract_round_trips_content_and_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, text, binary) = fixture(tmp.path());
    let out = tmp.path().join("out");

    let summary = BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();

    assert_eq!(
        fs::read_to_string(out.join("说明.txt")).unwrap(),
        String::from_utf8(text.clone()).unwrap()
    );
    assert_eq!(fs::read(out.join("子目录/数据.bin")).unwrap(), binary);
    assert_eq!(out.join("子目录/空文件.bin").metadata().unwrap().len(), 0);
    assert_eq!(summary.files_written, 3);
    assert_eq!(summary.dirs_created, 1);
    assert_eq!(summary.bytes_written, 1024 + text.len() as u64);
    assert_eq!(summary.skipped.len(), 0);
}

#[test]
fn extract_rejects_unsafe_entry_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("evil.7z");
    let mut writer = ArchiveWriter::create(&archive).unwrap();
    let entry = sevenz_rust2::ArchiveEntry {
        name: "../逃逸.txt".to_owned(),
        has_stream: true,
        ..sevenz_rust2::ArchiveEntry::default()
    };
    let mut payload: &[u8] = b"payload";
    writer
        .push_archive_entry(entry, Some(&mut payload))
        .unwrap();
    writer.finish().unwrap();

    let out = tmp.path().join("out");
    let summary = BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();

    assert_eq!(summary.files_written, 0);
    assert_eq!(summary.skipped.len(), 1);
    assert!(summary.skipped[0].name.contains("逃逸"));
    assert!(!out.join("逃逸.txt").exists());
    assert!(!tmp.path().join("逃逸.txt").exists());
}

#[test]
fn overwrite_policies_are_respected() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let out = tmp.path().join("out");
    let target = out.join("说明.txt");

    let mut options = default_options();
    BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    let first = fs::read(&target).unwrap();

    // Overwrite：内容不变，成功。
    options.overwrite = OverwritePolicy::Overwrite;
    BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), first);

    // Skip：冲突条目跳过并记录。
    options.overwrite = OverwritePolicy::Skip;
    let summary = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert!(summary.skipped.iter().any(|s| s.name.ends_with("说明.txt")));
    assert_eq!(fs::read(&target).unwrap(), first);

    // AutoRename：生成 “ (2)” 副本。
    options.overwrite = OverwritePolicy::AutoRename;
    BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert!(out.join("说明 (2).txt").exists());

    // Ask：未解析时返回 OverwriteUnresolved。
    options.overwrite = OverwritePolicy::Ask;
    let err = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap_err();
    assert!(matches!(err, MzipError::OverwriteUnresolved { .. }));
}

#[test]
fn extract_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let token = CancelToken::new();

    // 收到第一个进度后取消。
    let sink_token = token.clone();
    let sink: mzip_core::progress::ProgressSink = Arc::new(move |_: &Progress| {
        sink_token.cancel();
    });
    let ctx = TaskContext::with(sink, token);

    let out = tmp.path().join("out");
    let result = BACKEND.extract(&archive, &out, &default_options(), &ctx);
    assert!(matches!(result, Err(MzipError::Cancelled)));
}

#[test]
fn output_caps_stop_bomb_like_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let out = tmp.path().join("out");

    // 数据.bin 实际 1024 字节；上限 512 必须在写入前拦截。
    let options = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        limits: SafetyLimits {
            max_entry_output: Some(512),
            max_total_output: Some(512),
            ..SafetyLimits::default()
        },
        ..ExtractOptions::default()
    };
    let err = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::LimitExceeded { .. }),
        "got: {err:?}"
    );
    // 被拦截的条目不应留下半成品。
    let leftovers: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "mzip-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "临时文件应被清理");
}

#[test]
fn encrypted_archive_requires_and_accepts_password() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("机密.txt"), "top secret").unwrap();
    let archive = tmp.path().join("加密.7z");
    sevenz_rust2::compress_to_path_encrypted(&src, &archive, Password::new("p@ss")).unwrap();

    assert!(matches!(
        BACKEND.test(&archive, &TaskContext::new()),
        Err(MzipError::PasswordRequired { .. })
    ));
    assert!(
        BACKEND
            .test_with_password(&archive, Some("wrong"), &TaskContext::new())
            .is_err()
    );
    BACKEND
        .test_with_password(&archive, Some("p@ss"), &TaskContext::new())
        .unwrap();

    // 未提供密码：PasswordRequired。
    let out = tmp.path().join("out1");
    let err = BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::PasswordRequired { .. } | MzipError::WrongPassword
        ),
        "got: {err:?}"
    );

    // 错误密码：WrongPassword（或解码失败归为 InvalidArchive 也接受，取决于编码器报错路径）。
    let out = tmp.path().join("out2");
    let mut options = default_options();
    options.password = Some("wrong".to_owned());
    let err = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::WrongPassword | MzipError::InvalidArchive { .. }
        ),
        "got: {err:?}"
    );

    // 正确密码：解压成功。
    let out = tmp.path().join("out3");
    let mut options = default_options();
    options.password = Some("p@ss".to_owned());
    BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("机密.txt")).unwrap(),
        "top secret"
    );
}

#[test]
fn create_and_test_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("hello.txt"), "hello 7z").unwrap();
    let archive = tmp.path().join("a.7z");
    BACKEND
        .create(
            &archive,
            &[src],
            &mzip_core::options::CreateOptions {
                overwrite: OverwritePolicy::Overwrite,
                ..mzip_core::options::CreateOptions::default()
            },
            &TaskContext::new(),
        )
        .unwrap();
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
    assert!(
        BACKEND
            .list(&archive)
            .unwrap()
            .iter()
            .any(|e| e.name == "src/hello.txt")
    );
}

#[test]
fn extract_restores_file_modified_time() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    let input = src.join("时间戳.txt");
    fs::write(&input, "timestamp").unwrap();
    let expected = 1_600_000_000;
    mzip_core::path::restore_modified_time(&input, Some(expected)).unwrap();

    let archive = tmp.path().join("时间戳.7z");
    BACKEND
        .create(&archive, &[src], &create_opts(), &TaskContext::new())
        .unwrap();
    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();

    let actual = fs::metadata(out.join("src/时间戳.txt"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(actual, expected);
}

/// 解压条目选择：只命中单文件时其余条目不解出也不计入 skipped。
#[test]
fn extract_entry_filter_selects_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, binary) = fixture(tmp.path());

    let mut options = default_options();
    options.entries = Some(vec!["子目录/数据.bin".to_owned()]);
    let out = tmp.path().join("out");
    let summary = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();

    assert_eq!(summary.files_written, 1);
    assert_eq!(summary.bytes_written, 1024);
    assert!(
        summary.skipped.is_empty(),
        "被过滤条目不计入 skipped：{summary:?}"
    );
    assert_eq!(fs::read(out.join("子目录/数据.bin")).unwrap(), binary);
    assert!(!out.join("说明.txt").exists());
    assert!(!out.join("子目录/空文件.bin").exists());
}

/// 目录选择器（带与不带尾部 `/` 两种写法）命中整棵子树。
#[test]
fn extract_entry_filter_directory_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    for (label, selector) in [("no-slash", "子目录"), ("trailing-slash", "子目录/")] {
        let base = tmp.path().join(label);
        let (archive, _, binary) = fixture(&base);

        let mut options = default_options();
        options.entries = Some(vec![selector.to_owned()]);
        let out = base.join("out");
        let summary = BACKEND
            .extract(&archive, &out, &options, &TaskContext::new())
            .unwrap();

        assert_eq!(summary.files_written, 2, "{label}: 子树两个文件都应解出");
        assert_eq!(fs::read(out.join("子目录/数据.bin")).unwrap(), binary);
        assert_eq!(out.join("子目录/空文件.bin").metadata().unwrap().len(), 0);
        assert!(!out.join("说明.txt").exists());
    }
}

/// 空选择集解出 0 个条目；空字符串选择器等于整包。
#[test]
fn extract_entry_filter_empty_selection_and_empty_selector() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());

    // 空列表 = 0 条目
    let mut options = default_options();
    options.entries = Some(vec![]);
    let out = tmp.path().join("out-empty");
    let summary = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 0);
    assert_eq!(summary.skipped.len(), 0);
    assert!(out.is_dir());
    assert!(fs::read_dir(&out).unwrap().next().is_none());

    // Some([""]) = 整包
    let mut options = default_options();
    options.entries = Some(vec![String::new()]);
    let out = tmp.path().join("out-all");
    let summary = BACKEND
        .extract(&archive, &out, &options, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 3);
}

/// 删除单个条目后：list 中消失、其余条目仍在且可正常解压与校验。
#[test]
fn remove_entries_drops_file_and_rewrites_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, text, _) = fixture(tmp.path());

    BACKEND
        .remove_entries(
            &archive,
            &["子目录/数据.bin".to_owned()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    let entries = BACKEND.list(&archive).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(!names.iter().any(|n| n.ends_with("数据.bin")), "{names:?}");
    assert!(names.contains(&"说明.txt"));
    assert!(names.iter().any(|n| n.ends_with("空文件.bin")));

    BACKEND.test(&archive, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("说明.txt")).unwrap(),
        String::from_utf8(text.clone()).unwrap()
    );
    assert_eq!(out.join("子目录/空文件.bin").metadata().unwrap().len(), 0);
    assert!(!out.join("子目录/数据.bin").exists());
}

/// 删除目录子树（带与不带尾部 `/` 两种写法）。
#[test]
fn remove_entries_drops_directory_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    for (label, selector) in [("no-slash", "子目录"), ("trailing-slash", "子目录/")] {
        let base = tmp.path().join(label);
        let (archive, _, _) = fixture(&base);

        BACKEND
            .remove_entries(&archive, &[selector.to_owned()], None, &TaskContext::new())
            .unwrap();

        let names: Vec<String> = BACKEND
            .list(&archive)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["说明.txt".to_string()], "{label}");
        BACKEND.test(&archive, &TaskContext::new()).unwrap();
    }
}

/// 删除不存在的条目：静默忽略（幂等），条目集合保持不变且有效。
///
/// 注：重写后条目顺序可能与原包不同（无数据流的条目移至末尾），
/// 这里比较排序后的条目集合。
#[test]
fn remove_entries_unknown_name_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let mut before = BACKEND.list(&archive).unwrap();
    before.sort_by(|a, b| a.name.cmp(&b.name));

    BACKEND
        .remove_entries(
            &archive,
            &["不存在.txt".to_owned()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    let mut after = BACKEND.list(&archive).unwrap();
    after.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(after, before);
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
}

/// 删除全部条目后仍是有效的空压缩包。
#[test]
fn remove_entries_all_leaves_valid_empty_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());

    BACKEND
        .remove_entries(&archive, &[String::new()], None, &TaskContext::new())
        .unwrap();
    assert_eq!(BACKEND.list(&archive).unwrap().len(), 0);
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
}

/// 取消删除：原压缩包保持可用、无临时文件残留。
#[test]
fn remove_entries_cancel_keeps_original_and_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let before = BACKEND.list(&archive).unwrap();

    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(Arc::new(|_: &Progress| {}), token);
    let err = BACKEND
        .remove_entries(&archive, &["说明.txt".to_owned()], None, &ctx)
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled), "got: {err:?}");

    assert_eq!(
        BACKEND.list(&archive).unwrap(),
        before,
        "取消不得破坏原压缩包"
    );
    let leftovers: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "mzip-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "临时文件应被清理");
}

// ---------------------------------------------------------------------------
// P1-4 分卷 / P1-7 固实压缩
// ---------------------------------------------------------------------------

/// 近似不可压缩的伪随机字节（LCG），保证归档体积与输入相当，
/// 分卷测试可以稳定断言卷数与末卷余量。
fn pseudo_random(len: usize) -> Vec<u8> {
    let mut state = 0x1234_5678u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn create_opts() -> mzip_core::options::CreateOptions {
    mzip_core::options::CreateOptions {
        overwrite: OverwritePolicy::Overwrite,
        ..mzip_core::options::CreateOptions::default()
    }
}

/// 探测基名下的连续分卷（测试辅助，口径同后端）。
fn probe_volumes(first: &Path) -> Vec<std::path::PathBuf> {
    let base = first.with_extension("");
    let mut volumes = vec![first.to_path_buf()];
    for n in 2.. {
        let name = base.file_name().unwrap().to_string_lossy().into_owned();
        let path = base.with_file_name(format!("{name}.{n:03}"));
        if !path.is_file() {
            break;
        }
        volumes.push(path);
    }
    volumes
}

/// 生成包含近似不可压缩数据的分卷测试样本源目录。
fn volume_fixture(
    dir: &Path,
    text: &str,
    binary_len: usize,
) -> (std::path::PathBuf, String, Vec<u8>) {
    let src = dir.join("src");
    fs::create_dir_all(src.join("子目录")).unwrap();
    fs::write(src.join("说明.txt"), text).unwrap();
    let binary = pseudo_random(binary_len);
    fs::write(src.join("子目录/数据.bin"), &binary).unwrap();
    (src, text.to_owned(), binary)
}

/// 分卷创建往返：卷布局（全卷等大 + 末卷余量）、无单包残留，
/// list/extract/test 与单包一致；非整除大小。
#[test]
fn create_with_volumes_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, binary) = volume_fixture(tmp.path(), "mzip 分卷测试内容", 8193);

    let archive = tmp.path().join("样本.7z");
    let mut options = create_opts();
    options.volume = Some(4096);
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    let first = tmp.path().join("样本.7z.001");
    assert!(first.is_file(), "应生成 .001 首卷");
    assert!(!archive.exists(), "分卷模式不产生无后缀单包");

    let volumes = probe_volumes(&first);
    assert!(volumes.len() >= 2, "8KiB+ 样本按 4096 分卷至少 2 卷");
    for (idx, volume) in volumes.iter().enumerate() {
        let len = fs::metadata(volume).unwrap().len();
        if idx + 1 < volumes.len() {
            assert_eq!(len, 4096, "非末卷 {volume:?} 应为整卷大小");
        } else {
            assert!(len > 0 && len <= 4096, "末卷为余量: {len}");
        }
    }

    let entries = BACKEND.list(&first).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"src/说明.txt"), "{names:?}");
    assert!(names.contains(&"src/子目录/数据.bin"), "{names:?}");

    BACKEND.test(&first, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    BACKEND
        .extract(&first, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/说明.txt")).unwrap(), text);
    assert_eq!(fs::read(out.join("src/子目录/数据.bin")).unwrap(), binary);
}

/// 分卷大小低于 1KiB 视为非法输入。
#[test]
fn create_volume_size_below_minimum_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, _, _) = volume_fixture(tmp.path(), "x", 64);

    let archive = tmp.path().join("a.7z");
    let mut options = create_opts();
    options.volume = Some(512);
    let err = BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { ref message, .. } if message.contains("1024")),
        "got: {err:?}"
    );
    assert!(!tmp.path().join("a.7z.001").exists());
    assert!(!archive.exists());
}

/// 缺失中间卷：list/extract/test 都返回明确的 `InvalidArchive` 错误。
#[test]
fn volume_with_missing_part_reports_clear_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, _, _) = volume_fixture(tmp.path(), "缺卷测试", 8193);

    let archive = tmp.path().join("样本.7z");
    let mut options = create_opts();
    options.volume = Some(2048);
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();
    let first = tmp.path().join("样本.7z.001");
    assert!(probe_volumes(&first).len() >= 3, "样本应至少 3 卷");

    fs::remove_file(tmp.path().join("样本.7z.002")).unwrap();

    let err = BACKEND.list(&first).unwrap_err();
    assert!(
        matches!(&err, MzipError::InvalidArchive { message, .. } if message.contains("分卷不完整")),
        "list got: {err:?}"
    );
    let err = BACKEND
        .extract(
            &first,
            &tmp.path().join("o1"),
            &default_options(),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(&err, MzipError::InvalidArchive { message, .. } if message.contains("分卷不完整")),
        "extract got: {err:?}"
    );
    let err = BACKEND.test(&first, &TaskContext::new()).unwrap_err();
    assert!(
        matches!(&err, MzipError::InvalidArchive { message, .. } if message.contains("分卷不完整")),
        "test got: {err:?}"
    );
}

/// 密码 + 分卷组合：加密分卷可解压，错误密码被识别。
#[test]
fn password_with_volumes_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, binary) = volume_fixture(tmp.path(), "机密分卷", 4096);

    let archive = tmp.path().join("加密.7z");
    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    options.volume = Some(2048);
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();
    let first = tmp.path().join("加密.7z.001");
    assert!(probe_volumes(&first).len() >= 2);

    // 无密码 / 错密码
    let err = BACKEND
        .extract(
            &first,
            &tmp.path().join("o1"),
            &default_options(),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::PasswordRequired { .. } | MzipError::WrongPassword
        ),
        "got: {err:?}"
    );
    let mut wrong = default_options();
    wrong.password = Some("nope".to_owned());
    let err = BACKEND
        .extract(&first, &tmp.path().join("o2"), &wrong, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::WrongPassword | MzipError::InvalidArchive { .. }
        ),
        "got: {err:?}"
    );

    // 正密码：内容一致
    let mut good = default_options();
    good.password = Some("p@ss".to_owned());
    let out = tmp.path().join("out");
    BACKEND
        .extract(&first, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/说明.txt")).unwrap(), text);
    assert_eq!(fs::read(out.join("src/子目录/数据.bin")).unwrap(), binary);
}

/// 固实压缩：条目集合与非固实一致，往返内容一致，条目过滤可用。
#[test]
fn solid_create_round_trips_and_matches_non_solid_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("子目录")).unwrap();
    fs::write(src.join("说明.txt"), "mzip 固实测试").unwrap();
    fs::write(src.join("子目录/空文件.bin"), b"").unwrap();
    let binary = pseudo_random(3000);
    fs::write(src.join("子目录/数据.bin"), &binary).unwrap();

    let plain = tmp.path().join("普通.7z");
    BACKEND
        .create(
            &plain,
            std::slice::from_ref(&src),
            &create_opts(),
            &TaskContext::new(),
        )
        .unwrap();
    let solid = tmp.path().join("固实.7z");
    let mut options = create_opts();
    options.solid = true;
    BACKEND
        .create(&solid, &[src], &options, &TaskContext::new())
        .unwrap();

    // 条目集合一致（名称/类型/大小；compressed_size 在固实块口径下不同）
    let pick = |entries: Vec<mzip_core::entry::ArchiveEntry>| {
        let mut v: Vec<(String, bool, u64)> = entries
            .into_iter()
            .map(|e| (e.name, e.kind == mzip_core::entry::EntryKind::File, e.size))
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        pick(BACKEND.list(&solid).unwrap()),
        pick(BACKEND.list(&plain).unwrap())
    );

    BACKEND.test(&solid, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    let summary = BACKEND
        .extract(&solid, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 3);
    assert_eq!(
        fs::read_to_string(out.join("src/说明.txt")).unwrap(),
        "mzip 固实测试"
    );
    assert_eq!(fs::read(out.join("src/子目录/数据.bin")).unwrap(), binary);
    assert_eq!(
        fs::read(out.join("src/子目录/空文件.bin")).unwrap(),
        Vec::<u8>::new()
    );

    // 固实包上的条目过滤（跳过的条目读空推进解码器）
    let mut filtered = default_options();
    filtered.entries = Some(vec!["src/子目录/数据.bin".to_owned()]);
    let out2 = tmp.path().join("out-filtered");
    let summary = BACKEND
        .extract(&solid, &out2, &filtered, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 1);
    assert_eq!(fs::read(out2.join("src/子目录/数据.bin")).unwrap(), binary);
    assert!(!out2.join("src/说明.txt").exists());
}

/// 固实 + 密码组合往返。
#[test]
fn solid_with_password_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, binary) = volume_fixture(tmp.path(), "固实加密", 2048);

    let archive = tmp.path().join("固实加密.7z");
    let mut options = create_opts();
    options.solid = true;
    options.password = Some("secret".to_owned());
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    let mut wrong = default_options();
    wrong.password = Some("bad".to_owned());
    let err = BACKEND
        .extract(
            &archive,
            &tmp.path().join("o1"),
            &wrong,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::WrongPassword | MzipError::InvalidArchive { .. }
        ),
        "got: {err:?}"
    );

    let mut good = default_options();
    good.password = Some("secret".to_owned());
    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/说明.txt")).unwrap(), text);
    assert_eq!(fs::read(out.join("src/子目录/数据.bin")).unwrap(), binary);
}

#[test]
fn rename_in_volume_set_preserves_split_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, _) = volume_fixture(tmp.path(), "分卷重命名", 8193);
    let mut options = create_opts();
    options.volume = Some(2048);
    let ctx = TaskContext::new();
    BACKEND
        .create(&tmp.path().join("r.7z"), &[src], &options, &ctx)
        .unwrap();
    let first = tmp.path().join("r.7z.001");
    let unrelated = tmp.path().join("r.7z");
    fs::write(&unrelated, b"unrelated").unwrap();
    BACKEND
        .rename_entry(&first, "src/说明.txt", "src/new.txt", None, &ctx)
        .unwrap();
    assert_eq!(fs::read(unrelated).unwrap(), b"unrelated");
    assert_eq!(first.metadata().unwrap().len(), 2048);
    BACKEND.test(&first, &ctx).unwrap();
    let out = tmp.path().join("out");
    BACKEND
        .extract(&first, &out, &default_options(), &ctx)
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/new.txt")).unwrap(), text);
    assert!(!out.join("src/说明.txt").exists());
}

/// 分卷上的删除：保持分卷布局（等大 + 末卷余量），其余条目可解可测。
#[test]
fn remove_entries_on_volume_set_keeps_volume_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, _) = volume_fixture(tmp.path(), "分卷删除", 8193);

    let archive = tmp.path().join("样本.7z");
    let mut options = create_opts();
    options.volume = Some(2048);
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();
    let first = tmp.path().join("样本.7z.001");
    let before = probe_volumes(&first);
    assert!(before.len() >= 3);

    BACKEND
        .remove_entries(
            &first,
            &["src/子目录/数据.bin".to_owned()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    let after = probe_volumes(&first);
    // 删除绝大部分数据后归档显著缩小，卷数允许减少（甚至回落到单卷），
    // 但分卷布局必须仍然成立：非末卷等于原分卷大小、无单包残留。
    assert!(!after.is_empty(), "至少保留首卷 .001");
    assert!(!archive.exists(), "不得出现无后缀单包");
    for (idx, volume) in after.iter().enumerate() {
        let len = fs::metadata(volume).unwrap().len();
        if idx + 1 < after.len() {
            assert_eq!(len, 2048, "非末卷保持原分卷大小");
        }
    }

    let names: Vec<String> = BACKEND
        .list(&first)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(!names.iter().any(|n| n.ends_with("数据.bin")), "{names:?}");
    assert!(names.contains(&"src/说明.txt".to_owned()));

    BACKEND.test(&first, &TaskContext::new()).unwrap();
    let out = tmp.path().join("out");
    BACKEND
        .extract(&first, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/说明.txt")).unwrap(), text);
}

/// 单卷 `.001`（分卷大小大于归档）上的删除：仍保持单卷 .001 文件。
#[test]
fn remove_entries_on_single_volume_file_keeps_it_single() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, _, _) = volume_fixture(tmp.path(), "单卷删除", 512);

    let archive = tmp.path().join("样本.7z");
    let mut options = create_opts();
    options.volume = Some(1024 * 1024); // 远大于归档 → 单卷
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();
    let first = tmp.path().join("样本.7z.001");
    assert_eq!(probe_volumes(&first).len(), 1, "应只有 .001 单卷");

    BACKEND
        .remove_entries(
            &first,
            &["src/子目录/数据.bin".to_owned()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    assert!(first.is_file(), "删除后仍是单卷 .001");
    assert!(!tmp.path().join("样本.7z.002").exists());
    assert!(!archive.exists());
    let names: Vec<String> = BACKEND
        .list(&first)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, vec!["src/说明.txt".to_owned()]);
    BACKEND.test(&first, &TaskContext::new()).unwrap();
}

// ---------------------------------------------------------------------------
// P2-6 追加条目（add_entries）
// ---------------------------------------------------------------------------

/// 追加单文件与目录：原条目保留、新条目内容解出一致、包可通过校验。
/// 目录输入的条目名以目录自身名字为根，与 7z 创建路径同口径。
#[test]
fn add_entries_appends_file_and_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, text, binary) = fixture(tmp.path());

    let extra = tmp.path().join("新增.txt");
    fs::write(&extra, "追加内容").unwrap();
    let dir = tmp.path().join("资料");
    fs::create_dir_all(dir.join("子")).unwrap();
    fs::write(dir.join("子/新.bin"), b"new-bin").unwrap();

    BACKEND
        .add_entries(&archive, &[extra, dir], &create_opts(), &TaskContext::new())
        .unwrap();

    let names: Vec<String> = BACKEND
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"说明.txt".to_owned()), "{names:?}");
    assert!(names.contains(&"新增.txt".to_owned()), "{names:?}");
    assert!(names.contains(&"资料/子/新.bin".to_owned()), "{names:?}");
    BACKEND.test(&archive, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("说明.txt")).unwrap(),
        String::from_utf8(text.clone()).unwrap()
    );
    assert_eq!(
        fs::read_to_string(out.join("新增.txt")).unwrap(),
        "追加内容"
    );
    assert_eq!(fs::read(out.join("子目录/数据.bin")).unwrap(), binary);
    assert_eq!(fs::read(out.join("资料/子/新.bin")).unwrap(), b"new-bin");
}

/// 空压缩包追加：结果只含新条目且仍为有效包。
#[test]
fn add_entries_into_empty_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    BACKEND
        .remove_entries(&archive, &[String::new()], None, &TaskContext::new())
        .unwrap();
    assert_eq!(BACKEND.list(&archive).unwrap().len(), 0);

    let extra = tmp.path().join("首件.txt");
    fs::write(&extra, b"first").unwrap();
    BACKEND
        .add_entries(&archive, &[extra], &create_opts(), &TaskContext::new())
        .unwrap();

    let entries = BACKEND.list(&archive).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "首件.txt");
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
}

/// 取消追加：原压缩包保持可用、无临时文件残留。
#[test]
fn add_entries_cancel_keeps_original_and_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let before = BACKEND.list(&archive).unwrap();

    let extra = tmp.path().join("新增.txt");
    fs::write(&extra, "取消测试").unwrap();

    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(Arc::new(|_: &Progress| {}), token);
    let err = BACKEND
        .add_entries(&archive, &[extra], &create_opts(), &ctx)
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled), "got: {err:?}");

    assert_eq!(BACKEND.list(&archive).unwrap(), before, "取消不得破坏原包");
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
    let leftovers: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".mzip-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "临时文件应被清理");
}

/// 追加与删除组合：先删后加，被删子树不复活、新条目在，条目集合无残留。
#[test]
fn add_entries_composes_with_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, text, _) = fixture(tmp.path());

    BACKEND
        .remove_entries(&archive, &["子目录".to_owned()], None, &TaskContext::new())
        .unwrap();
    let extra = tmp.path().join("新.txt");
    fs::write(&extra, "n").unwrap();
    BACKEND
        .add_entries(&archive, &[extra], &create_opts(), &TaskContext::new())
        .unwrap();

    let mut names: Vec<String> = BACKEND
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["新.txt".to_owned(), "说明.txt".to_owned()]);
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("说明.txt")).unwrap(),
        String::from_utf8(text.clone()).unwrap()
    );
    assert!(!out.join("子目录").exists());
}

/// 加密包追加：无密码报 PasswordRequired；正确密码可追加且新条目可解出。
#[test]
fn add_entries_on_encrypted_archive_requires_password() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("机密.txt"), "top secret").unwrap();
    let archive = tmp.path().join("加密.7z");
    sevenz_rust2::compress_to_path_encrypted(&src, &archive, Password::new("p@ss")).unwrap();

    let extra = tmp.path().join("追加.txt");
    fs::write(&extra, "added").unwrap();

    // 无密码：明确报错（保留条目无法解密重写），原包保持可用。
    let err = BACKEND
        .add_entries(
            &archive,
            std::slice::from_ref(&extra),
            &create_opts(),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::PasswordRequired { .. }),
        "got: {err:?}"
    );
    assert!(archive.is_file());

    // 正确密码：追加成功；加密包 list 不可用（既有口径），用带密码解压
    // 验证新旧条目都在且内容一致。
    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    BACKEND
        .add_entries(&archive, &[extra], &options, &TaskContext::new())
        .unwrap();

    let mut extract = default_options();
    extract.password = Some("p@ss".to_owned());
    let out = tmp.path().join("out");
    let summary = BACKEND
        .extract(&archive, &out, &extract, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 2);
    assert_eq!(
        fs::read_to_string(out.join("机密.txt")).unwrap(),
        "top secret"
    );
    assert_eq!(fs::read_to_string(out.join("追加.txt")).unwrap(), "added");
}

/// 分卷包上的追加：保持分卷布局（等大 + 末卷余量），新旧条目可解可测。
#[test]
fn add_entries_on_volume_set_keeps_volume_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, text, _) = volume_fixture(tmp.path(), "分卷追加", 4097);

    let archive = tmp.path().join("样本.7z");
    let mut options = create_opts();
    options.volume = Some(4096);
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();
    let first = tmp.path().join("样本.7z.001");
    assert!(probe_volumes(&first).len() >= 2, "初始应为多卷");

    let extra = tmp.path().join("追加.txt");
    fs::write(&extra, "volume-add").unwrap();
    BACKEND
        .add_entries(&first, &[extra], &create_opts(), &TaskContext::new())
        .unwrap();

    let volumes = probe_volumes(&first);
    assert_ne!(volumes.len(), 0);
    assert!(!archive.exists(), "不得出现无后缀单包");
    for (idx, volume) in volumes.iter().enumerate() {
        let len = fs::metadata(volume).unwrap().len();
        if idx + 1 < volumes.len() {
            assert_eq!(len, 4096, "非末卷保持原分卷大小");
        } else {
            assert!(len > 0 && len <= 4096, "末卷为余量: {len}");
        }
    }

    let names: Vec<String> = BACKEND
        .list(&first)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"src/说明.txt".to_owned()), "{names:?}");
    assert!(names.contains(&"追加.txt".to_owned()), "{names:?}");
    BACKEND.test(&first, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    BACKEND
        .extract(&first, &out, &default_options(), &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("src/说明.txt")).unwrap(), text);
    assert_eq!(
        fs::read_to_string(out.join("追加.txt")).unwrap(),
        "volume-add"
    );
}

/// 空输入：返回明确错误且原包不变。
#[test]
fn add_entries_rejects_empty_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let (archive, _, _) = fixture(tmp.path());
    let before = BACKEND.list(&archive).unwrap();

    let err = BACKEND
        .add_entries(&archive, &[], &create_opts(), &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
    assert_eq!(BACKEND.list(&archive).unwrap(), before);
}

// ---------- 包内编辑（rename / copy / move + 加密删除，edit.rs） ----------

fn make_tree(path: &std::path::Path) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"A").unwrap();
    std::fs::create_dir_all(dir.path().join("d/c")).unwrap();
    std::fs::write(dir.path().join("d/b.txt"), b"B").unwrap();
    std::fs::write(dir.path().join("d/c/c.txt"), b"C").unwrap();
    BACKEND
        .create(
            path,
            &[dir.path().join("a.txt"), dir.path().join("d")],
            &mzip_core::options::CreateOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
}

fn sevenz_names(path: &std::path::Path) -> Vec<String> {
    BACKEND
        .list(path)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect()
}

#[test]
fn rename_file_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("r.7z");
    make_tree(&archive);
    BACKEND
        .rename_entry(
            &archive,
            "a.txt",
            "a-renamed.txt",
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let list = sevenz_names(&archive);
    assert!(list.contains(&"a-renamed.txt".to_owned()), "list: {list:?}");
    assert!(!list.contains(&"a.txt".to_owned()));
    assert!(list.contains(&"d/b.txt".to_owned()), "list: {list:?}");
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
}

#[test]
fn rename_directory_entry_moves_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rd.7z");
    make_tree(&archive);
    BACKEND
        .rename_entry(&archive, "d", "e", None, &TaskContext::new())
        .unwrap();
    let list = sevenz_names(&archive);
    assert!(list.contains(&"e/c/c.txt".to_owned()), "list: {list:?}");
    assert!(!list.iter().any(|n| n.starts_with("c/")), "list: {list:?}");
}

#[test]
fn rename_missing_entry_reports_error_and_keeps_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm.7z");
    make_tree(&archive);
    let before = sevenz_names(&archive);
    let err = BACKEND
        .rename_entry(&archive, "nope.txt", "x.txt", None, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
    assert_eq!(sevenz_names(&archive), before);
}

#[test]
fn copy_entry_same_archive_creates_duplicate() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("c.7z");
    make_tree(&archive);
    BACKEND
        .copy_entries(
            &archive,
            &archive,
            &["a.txt".to_owned()],
            Some("a-copy.txt"),
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let list = sevenz_names(&archive);
    assert!(list.contains(&"a.txt".to_owned()));
    assert!(list.contains(&"a-copy.txt".to_owned()));
    BACKEND.test(&archive, &TaskContext::new()).unwrap();
}

#[test]
fn move_entry_between_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src.7z");
    let dest = tmp.path().join("dest.7z");
    make_tree(&src);
    BACKEND
        .create(
            &dest,
            &[std::env::current_dir().unwrap().join("Cargo.toml")],
            &mzip_core::options::CreateOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
    BACKEND
        .move_entries(
            &src,
            &dest,
            &["d/b.txt".to_owned()],
            None,
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let dest_list = sevenz_names(&dest);
    assert!(
        dest_list.contains(&"d/b.txt".to_owned()),
        "dest: {dest_list:?}"
    );
    let src_list = sevenz_names(&src);
    assert!(
        !src_list.contains(&"d/b.txt".to_owned()),
        "src: {src_list:?}"
    );
    assert!(src_list.contains(&"a.txt".to_owned()));
}

/// 加密 7z 删除：带密码删除成功、不带密码返回 `PasswordRequired`。
#[test]
fn encrypted_remove_entries_requires_and_accepts_password() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"K").unwrap();
    std::fs::write(dir.path().join("drop.txt"), b"D").unwrap();
    let archive = tmp.path().join("enc.7z");
    let options = mzip_core::options::CreateOptions {
        password: Some("p@ss".to_owned()),
        encrypt_names: true,
        ..mzip_core::options::CreateOptions::default()
    };
    BACKEND
        .create(
            &archive,
            &[dir.path().join("keep.txt"), dir.path().join("drop.txt")],
            &options,
            &TaskContext::new(),
        )
        .unwrap();

    // 不带密码：删除应报需要密码
    let err = BACKEND
        .remove_entries(
            &archive,
            &["drop.txt".to_owned()],
            None,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::PasswordRequired { .. } | MzipError::InvalidInput { .. }
        ),
        "应报需要密码，实际 {err:?}"
    );

    // 加密包的 list 也报 PasswordRequired（7z 头部加密，trait list 无密码参数）
    assert!(matches!(
        BACKEND.list(&archive),
        Err(MzipError::PasswordRequired { .. })
    ));

    // 带正确密码：删除成功
    BACKEND
        .remove_entries(
            &archive,
            &["drop.txt".to_owned()],
            Some("p@ss"),
            &TaskContext::new(),
        )
        .unwrap();
    // 删除后仍是加密包：list 仍报 PasswordRequired
    assert!(matches!(
        BACKEND.list(&archive),
        Err(MzipError::PasswordRequired { .. })
    ));
    // 加密属性保留：错误密码解压失败，正确密码解压成功且内容正确
    let wrong = ExtractOptions {
        password: Some("nope".to_owned()),
        ..ExtractOptions::default()
    };
    let out = tmp.path().join("out");
    assert!(
        BACKEND
            .extract(&archive, &out, &wrong, &TaskContext::new())
            .is_err()
    );
    let good = ExtractOptions {
        password: Some("p@ss".to_owned()),
        ..ExtractOptions::default()
    };
    BACKEND
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"K");
    assert!(!out.join("drop.txt").exists(), "已删除条目不应解出");
}

/// 非固实 7z 压缩中进度必须逐条目上报，且 `bytes_written`（临时包实际大小）
/// 随压缩动态增长（「压缩后」口径）。
#[test]
fn create_non_solid_reports_entry_progress_and_output_bytes() {
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut state = 0x1234_5678_u32;
    for i in 0..6 {
        let payload: Vec<u8> = (0..60_000u32)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                u8::try_from((state >> 24) & 0xff).unwrap()
            })
            .collect();
        std::fs::write(dir.path().join(format!("f{i}.bin")), &payload).unwrap();
    }

    let snapshots: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: ProgressSink = {
        let snapshots = Arc::clone(&snapshots);
        Arc::new(move |p: &Progress| {
            snapshots.lock().unwrap().push(p.clone());
        })
    };
    let ctx = TaskContext::with(sink, CancelToken::new());
    let output = tmp.path().join("out.7z");
    BACKEND
        .create(
            &output,
            &[dir.path().join("f0.bin"), dir.path().join("f1.bin")],
            &mzip_core::options::CreateOptions::default(),
            &ctx,
        )
        .unwrap();

    let snaps = snapshots.lock().unwrap();
    // 逐条目进度（非固实至少两条条目快照，entries_total 已知）
    assert!(
        snaps.iter().any(|p| p.entries_total == Some(2)),
        "应有 entries_total=2 的快照（非固实逐条目上报）：{} 条",
        snaps.len()
    );
    // 压缩中输出字节数动态增长
    let mid = snaps
        .iter()
        .any(|p| p.bytes_written > 0 && p.bytes_done < p.bytes_total.unwrap_or(u64::MAX));
    assert!(mid, "应有压缩中 bytes_written>0 的快照");
    let final_written = snaps.iter().map(|p| p.bytes_written).max().unwrap();
    assert!(final_written > 0, "最终快照的 bytes_written 应大于 0");
}

/// 加密文件名（`encrypt_names`）默认关闭：密码只加密内容，文件名明文——
/// 无密码 list 成功，无密码解压报 PasswordRequired，带密码解压内容一致。
#[test]
fn encrypted_without_name_encryption_lists_without_password() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("机密.txt"), "top secret").unwrap();
    let archive = tmp.path().join("内容加密.7z");

    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    assert!(!options.encrypt_names, "默认应关闭加密文件名");
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    // 头明文：无密码即可浏览条目名
    let entries = BACKEND.list(&archive).unwrap();
    assert!(
        entries.iter().any(|e| e.name.contains("机密.txt")),
        "头明文加密包应能无密码列出条目：{entries:?}"
    );

    assert!(entries.iter().any(|e| !e.is_dir() && e.is_encrypted));

    // 内容仍加密：无密码解压报错
    let err = BACKEND
        .extract(
            &archive,
            &tmp.path().join("o1"),
            &default_options(),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::PasswordRequired { .. } | MzipError::WrongPassword
        ),
        "got: {err:?}"
    );

    // 带密码解压成功
    let mut good = default_options();
    good.password = Some("p@ss".to_owned());
    let out = tmp.path().join("o2");
    BACKEND
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("src/机密.txt")).unwrap(),
        "top secret"
    );
}

/// 加密文件名开启：归档头加密——无密码 `list` 报 `PasswordRequired`，
/// `list_with_password` 正确密码成功、错误密码报错，带密码解压内容一致。
#[test]
fn encrypted_with_name_encryption_requires_password_to_browse() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("机密.txt"), "top secret").unwrap();
    let archive = tmp.path().join("头加密.7z");

    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    options.encrypt_names = true;
    BACKEND
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    // 头加密：无密码浏览被拒
    let err = BACKEND.list(&archive).unwrap_err();
    assert!(
        matches!(err, MzipError::PasswordRequired { .. }),
        "got: {err:?}"
    );

    // 错误密码浏览被拒
    let err = BACKEND.list_with_password(&archive, "nope").unwrap_err();
    assert!(
        matches!(
            err,
            MzipError::WrongPassword | MzipError::InvalidArchive { .. }
        ),
        "got: {err:?}"
    );

    // 正确密码：浏览与解压都成功
    let entries = BACKEND.list_with_password(&archive, "p@ss").unwrap();
    assert!(entries.iter().any(|e| e.name.contains("机密.txt")));
    let mut good = default_options();
    good.password = Some("p@ss".to_owned());
    let out = tmp.path().join("out");
    BACKEND
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(out.join("src/机密.txt")).unwrap(),
        "top secret"
    );
}

/// 编辑重写保持头加密属性：头明文加密包删除条目后仍无密码可见；
/// 头加密包删除条目（带密码）后浏览仍需密码。
#[test]
fn remove_entries_preserves_name_encryption_state() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), "aaa").unwrap();
    fs::write(src.join("b.txt"), "bbb").unwrap();

    // 头明文加密包
    let plain = tmp.path().join("明文头.7z");
    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    BACKEND
        .create(
            &plain,
            std::slice::from_ref(&src),
            &options,
            &TaskContext::new(),
        )
        .unwrap();
    BACKEND
        .remove_entries(
            &plain,
            &["src/b.txt".to_owned()],
            Some("p@ss"),
            &TaskContext::new(),
        )
        .unwrap();
    let entries = BACKEND.list(&plain).unwrap();
    assert!(entries.iter().any(|e| e.name.contains("a.txt")));

    // 头加密包
    let encrypted = tmp.path().join("加密头.7z");
    let mut options = create_opts();
    options.password = Some("p@ss".to_owned());
    options.encrypt_names = true;
    BACKEND
        .create(&encrypted, &[src], &options, &TaskContext::new())
        .unwrap();
    BACKEND
        .remove_entries(
            &encrypted,
            &["src/b.txt".to_owned()],
            Some("p@ss"),
            &TaskContext::new(),
        )
        .unwrap();
    let err = BACKEND.list(&encrypted).unwrap_err();
    assert!(
        matches!(err, MzipError::PasswordRequired { .. }),
        "删除重写后应保持头加密：{err:?}"
    );
    let entries = BACKEND.list_with_password(&encrypted, "p@ss").unwrap();
    assert!(entries.iter().any(|e| e.name.contains("a.txt")));
    assert!(!entries.iter().any(|e| e.name.contains("b.txt")));
}

#[test]
fn empty_dirs_survive_creation_and_append() {
    for solid in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src/empty")).unwrap();
        fs::write(root.join("src/data"), "content").unwrap();
        fs::create_dir(root.join("extra")).unwrap();
        let archive = root.join("dirs.7z");
        let options = mzip_core::CreateOptions {
            solid,
            ..Default::default()
        };
        let ctx = TaskContext::new();
        let only = root.join("empty.7z");
        BACKEND
            .create(&only, &[root.join("extra")], &options, &ctx)
            .unwrap();
        assert_eq!(BACKEND.list(&only).unwrap()[0].name, "extra/");
        BACKEND
            .create(&archive, &[root.join("src")], &options, &ctx)
            .unwrap();
        BACKEND
            .add_entries(&archive, &[root.join("extra")], &options, &ctx)
            .unwrap();
        for keep_empty_dirs in [false, true] {
            let out = root.join(keep_empty_dirs.to_string());
            BACKEND
                .extract(
                    &archive,
                    &out,
                    &ExtractOptions {
                        keep_empty_dirs,
                        ..Default::default()
                    },
                    &ctx,
                )
                .unwrap();
            assert_eq!(out.join("src/empty").is_dir(), keep_empty_dirs);
            assert_eq!(out.join("extra").is_dir(), keep_empty_dirs);
            assert_eq!(fs::read(out.join("src/data")).unwrap(), b"content");
        }
    }
}

#[test]
fn transfer_shared_folder_once_and_preserve_contents() {
    for moving in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source.7z");
        let dest = target.path().join("destination.7z");
        make_tree(&src);
        let seed = target.path().join("seed");
        fs::write(&seed, b"seed").unwrap();
        let ctx = TaskContext::new();
        BACKEND
            .create(&dest, &[seed], &create_opts(), &ctx)
            .unwrap();
        let selected = ["d/b.txt".into(), "d/c/c.txt".into(), "d/c".into()];
        let before = fs::read(&src).unwrap();
        if moving {
            BACKEND
                .move_entries(&src, &dest, &selected, None, None, &ctx)
                .unwrap();
            assert_eq!(sevenz_names(&src), ["a.txt"]);
        } else {
            BACKEND
                .copy_entries(&src, &dest, &selected, None, None, &ctx)
                .unwrap();
            assert_eq!(fs::read(&src).unwrap(), before);
        }
        let mut items = sevenz_names(&dest);
        items.sort();
        assert_eq!(items, ["d/b.txt", "d/c/c.txt", "seed"]);
        let out = tmp.path().join("out");
        BACKEND
            .extract(&dest, &out, &default_options(), &ctx)
            .unwrap();
        assert_eq!(fs::read(out.join("d/b.txt")).unwrap(), b"B");
        assert_eq!(fs::read(out.join("d/c/c.txt")).unwrap(), b"C");
        BACKEND.test(&src, &ctx).unwrap();
    }
}

#[test]
fn transfer_rejects_conflicts_and_incomplete_selection_without_modifying_either_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.7z");
    let dest = tmp.path().join("destination.7z");
    make_tree(&src);
    make_tree(&dest);
    let ctx = TaskContext::new();
    BACKEND
        .remove_entries(&dest, &["d".into()], None, &ctx)
        .unwrap();
    let before = (fs::read(&src).unwrap(), fs::read(&dest).unwrap());
    for names in [
        vec!["d/b.txt".into(), "a.txt".into()],
        vec!["d/b.txt".into(), "d/missing".into()],
        vec![],
        vec![String::new()],
    ] {
        assert!(
            BACKEND
                .move_entries(&src, &dest, &names, None, None, &ctx)
                .is_err()
        );
        assert_eq!((fs::read(&src).unwrap(), fs::read(&dest).unwrap()), before);
    }
}

#[test]
fn transfer_nested_copy_changes_only_selected_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.7z");
    make_tree(&src);
    let ctx = TaskContext::new();
    BACKEND
        .copy_entries(
            &src,
            &src,
            &["d/b.txt".into()],
            Some("d/new.txt"),
            None,
            &ctx,
        )
        .unwrap();
    let out = tmp.path().join("out");
    BACKEND
        .extract(&src, &out, &default_options(), &ctx)
        .unwrap();
    assert_eq!(fs::read(out.join("d/new.txt")).unwrap(), b"B");
    assert_eq!(sevenz_names(&src).len(), 4);
}

#[test]
fn encrypted_volume_move_preserves_both_sets_and_rejects_bad_password() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let (root, _, bytes) = volume_fixture(tmp.path(), "keep", 8193);
    let seed = other.path().join("seed");
    fs::write(&seed, pseudo_random(4097)).unwrap();
    let ctx = TaskContext::new();
    let mut options = create_opts();
    options.password = Some("test-only".into());
    options.encrypt_names = true;
    options.volume = Some(2048);
    let src = tmp.path().join("from.7z.001");
    let dest = other.path().join("to.7z.001");
    BACKEND
        .create(&src.with_extension(""), &[root], &options, &ctx)
        .unwrap();
    BACKEND
        .create(&dest.with_extension(""), &[seed], &options, &ctx)
        .unwrap();
    let snapshot = || {
        probe_volumes(&src)
            .into_iter()
            .chain(probe_volumes(&dest))
            .map(|p| fs::read(p).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    let selection = ["src/子目录".into()];
    assert!(
        BACKEND
            .move_entries(&src, &dest, &selection, None, Some("wrong"), &ctx)
            .is_err()
    );
    assert_eq!(before, snapshot());
    let password = options.password.as_deref();
    BACKEND
        .move_entries(&src, &dest, &selection, None, password, &ctx)
        .unwrap();
    assert_eq!(probe_volumes(&src).len(), 1);
    assert!(probe_volumes(&dest).len() > 2);
    for archive in [&src, &dest] {
        assert!(BACKEND.list(archive).is_err());
        BACKEND.test_with_password(archive, password, &ctx).unwrap();
    }
    let out = tmp.path().join("out");
    let extract = ExtractOptions {
        password: options.password,
        ..default_options()
    };
    BACKEND.extract(&dest, &out, &extract, &ctx).unwrap();
    assert_eq!(fs::read(out.join("src/子目录/数据.bin")).unwrap(), bytes);
    assert_eq!(fs::read(out.join("seed")).unwrap(), pseudo_random(4097));
}

#[test]
fn cancelled_transfer_preserves_archives_and_preexisting_temporary_names() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.7z");
    let dest = tmp.path().join("b.7z");
    let reserved = tmp.path().join(".a.7z.mzip-tmp");
    fs::write(&reserved, b"keep").unwrap();
    make_tree(&src);
    make_tree(&dest);
    let before = (fs::read(&src).unwrap(), fs::read(&dest).unwrap());
    let token = CancelToken::new();
    let cancel = token.clone();
    let ctx = TaskContext::with(
        Arc::new(move |_| {
            cancel.cancel();
        }),
        token,
    );
    let result = BACKEND.move_entries(&src, &dest, &["a.txt".into()], Some("new.txt"), None, &ctx);
    assert!(matches!(result, Err(MzipError::Cancelled)));
    assert_eq!((fs::read(&src).unwrap(), fs::read(&dest).unwrap()), before);
    assert_eq!(fs::read(reserved).unwrap(), b"keep");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 3);
}

#[test]
fn transfer_password_does_not_encrypt_other_plain_files() {
    for encrypted_source in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = TaskContext::new();
        let src = tmp.path().join("src.7z");
        let dest = tmp.path().join("dest.7z");
        let mut protected = create_opts();
        protected.password = Some("test-only".into());
        let plain = create_opts();
        let seed = tmp.path().join("seed");
        let item = tmp.path().join("item");
        let keep = tmp.path().join("keep");
        for file in [&seed, &item, &keep] {
            fs::write(file, b"test").unwrap();
        }
        let (source_options, target_options) = if encrypted_source {
            (&protected, &plain)
        } else {
            (&plain, &protected)
        };
        BACKEND
            .create(&src, &[item, keep], source_options, &ctx)
            .unwrap();
        BACKEND
            .create(&dest, &[seed], target_options, &ctx)
            .unwrap();
        let password = protected.password.as_deref();
        BACKEND
            .move_entries(&src, &dest, &["item".into()], None, password, &ctx)
            .unwrap();
        let flags = |path: &Path| {
            BACKEND
                .list(path)
                .unwrap()
                .into_iter()
                .map(|entry| (entry.name, entry.is_encrypted))
                .collect::<std::collections::HashMap<_, _>>()
        };
        assert_eq!(flags(&src)["keep"], encrypted_source);
        assert_eq!(flags(&dest)["seed"], !encrypted_source);
        assert!(flags(&dest)["item"]);
        for path in [&src, &dest] {
            BACKEND.test_with_password(path, password, &ctx).unwrap();
        }
    }
}
