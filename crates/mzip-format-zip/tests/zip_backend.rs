//! mzip-format-zip 集成测试：
//! 往返（中文/空文件/空目录/嵌套）、压缩等级、路径穿越、同名冲突策略、
//! 取消与临时文件清理、损坏检测、ZIP64、安全限制与错误分类、
//! 实际解压输出硬限制（含伪造声明大小的压缩炸弹）、
//! 条目选择过滤与删除条目（`remove_entries`）。

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use mzip_core::MzipError;
use mzip_core::backend::ArchiveBackend;
use mzip_core::options::{
    CompressionLevel, CreateOptions, ExtractOptions, OverwritePolicy, SafetyLimits,
};
use mzip_core::progress::{CancelToken, PauseToken, Progress, ProgressSink, TaskContext};
use mzip_format_zip::ZipBackend;
use zip::write::SimpleFileOptions;

fn backend() -> ZipBackend {
    ZipBackend::new()
}

fn create_opts(policy: OverwritePolicy, level: CompressionLevel) -> CreateOptions {
    CreateOptions {
        overwrite: policy,
        level,
        ..CreateOptions::default()
    }
}

fn extract_opts(policy: OverwritePolicy) -> ExtractOptions {
    ExtractOptions {
        overwrite: policy,
        ..ExtractOptions::default()
    }
}

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn read_file(path: &Path) -> Vec<u8> {
    let mut buf = Vec::new();
    fs::File::open(path).unwrap().read_to_end(&mut buf).unwrap();
    buf
}

/// 用 zip crate 直接构造任意（含恶意）条目名的压缩包。
fn craft_archive(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    for (name, content) in entries {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap();
}

/// 手工构造 Stored 条目的最小 ZIP 字节，用于绕过 zip crate 写入端的
/// 重复文件名检查（读取端允许重复条目）。
#[allow(clippy::cast_possible_truncation)] // ZIP 头部字段宽度固定，测试数据远小于上限
fn craft_raw_stored(path: &Path, entries: &[(&str, &[u8])]) {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let put16 = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
    let put32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());

    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut offsets = Vec::new();
    for (name, content) in entries {
        offsets.push(out.len() as u32);
        let (crc, len) = (crc32(content), content.len() as u32);
        put32(&mut out, 0x0403_4B50); // 本地文件头
        put16(&mut out, 20); // 版本
        put16(&mut out, 0x0800); // UTF-8 标志
        put16(&mut out, 0); // Stored
        put16(&mut out, 0); // 时间
        put16(&mut out, 0x0021); // 日期 1980-01-01
        put32(&mut out, crc);
        put32(&mut out, len);
        put32(&mut out, len);
        put16(&mut out, name.len() as u16);
        put16(&mut out, 0); // extra 长度
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(content);
    }
    let cd_offset = out.len() as u32;
    for ((name, content), &off) in entries.iter().zip(&offsets) {
        let (crc, len) = (crc32(content), content.len() as u32);
        put32(&mut central, 0x0201_4B50); // 中央目录头
        put16(&mut central, 20);
        put16(&mut central, 20);
        put16(&mut central, 0x0800);
        put16(&mut central, 0); // Stored
        put16(&mut central, 0); // 时间
        put16(&mut central, 0x0021); // 日期
        put32(&mut central, crc);
        put32(&mut central, len);
        put32(&mut central, len);
        put16(&mut central, name.len() as u16);
        put16(&mut central, 0); // extra
        put16(&mut central, 0); // comment
        put16(&mut central, 0); // 磁盘号
        put16(&mut central, 0); // 内部属性
        put32(&mut central, 0); // 外部属性
        put32(&mut central, off);
        central.extend_from_slice(name.as_bytes());
    }
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    put32(&mut out, 0x0605_4B50); // EOCD
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, entries.len() as u16);
    put16(&mut out, entries.len() as u16);
    put32(&mut out, cd_size);
    put32(&mut out, cd_offset);
    put16(&mut out, 0);
    fs::write(path, out).unwrap();
}

/// 目录内（含子目录）是否存在未清理的临时文件。
fn has_tmp_leftover(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".mzip-tmp"))
            {
                return true;
            }
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    false
}

/// 将归档内每个条目的未压缩大小（本地头与中央目录）篡改为 `lie`，
/// 压缩大小与 CRC 保持真实值：声明大小预检会通过，但 Deflate 实际
/// 解压输出远超声明——模拟伪造头部的压缩炸弹（zip crate 读取端只用
/// 声明的压缩大小限制原始流，不按未压缩大小截断输出）。
fn lie_uncompressed_sizes(path: &Path, lie: u32) {
    let rd16 = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let rd32 = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut b = fs::read(path).unwrap();
    let eocd = b
        .windows(4)
        .rposition(|w| w == [0x50, 0x4B, 0x05, 0x06])
        .expect("找不到 EOCD");
    let count = usize::from(rd16(&b, eocd + 10));
    let mut pos = rd32(&b, eocd + 16) as usize;
    for _ in 0..count {
        assert_eq!(&b[pos..pos + 4], &[0x50, 0x4B, 0x01, 0x02], "中央目录头");
        let lie_le = lie.to_le_bytes();
        b[pos + 24..pos + 28].copy_from_slice(&lie_le); // 中央目录：未压缩大小
        let local = rd32(&b, pos + 42) as usize;
        assert_eq!(
            &b[local..local + 4],
            &[0x50, 0x4B, 0x03, 0x04],
            "本地文件头"
        );
        b[local + 22..local + 26].copy_from_slice(&lie_le); // 本地头：未压缩大小
        pos += 46
            + usize::from(rd16(&b, pos + 28))
            + usize::from(rd16(&b, pos + 30))
            + usize::from(rd16(&b, pos + 32));
    }
    fs::write(path, b).unwrap();
}

/// 生成超过单块拷贝缓冲（256 KiB）的高压缩比内容。
fn compressible(kib: usize) -> Vec<u8> {
    vec![b'A'; kib * 1024]
}

/// 断言解压因超出实际上限失败，且目标目录无残留文件/临时文件。
#[track_caller]
fn assert_limited_clean(archive: &Path, target: &Path, opts: &ExtractOptions) -> MzipError {
    let err = backend()
        .extract(archive, target, opts, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::LimitExceeded { .. }),
        "应为 LimitExceeded：{err}"
    );
    assert!(!has_tmp_leftover(target), "不应留下临时文件");
    err
}

#[test]
fn create_list_extract_roundtrip_chinese_empty_and_nested() {
    const README: &str = "mzip 第一阶段测试";
    const REPORT: &str = "中文内容：压缩与解压";

    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("资料");
    write_file(&src.join("readme.md"), README.as_bytes());
    write_file(
        &src.join("文档/报告 第1期.txt"),
        REPORT.repeat(100).as_bytes(),
    );
    write_file(&src.join("空文件.txt"), b"");
    fs::create_dir_all(src.join("空目录")).unwrap();

    let output = tmp.path().join("资料.zip");
    backend()
        .create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    let entries = backend().list(&output).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"资料/"));
    assert!(names.contains(&"资料/readme.md"));
    assert!(names.contains(&"资料/文档/报告 第1期.txt"));
    assert!(names.contains(&"资料/空文件.txt"));
    assert!(names.contains(&"资料/空目录/"));
    let file_entry = entries.iter().find(|e| e.name == "资料/readme.md").unwrap();
    assert_eq!(file_entry.size, README.len() as u64);
    assert!(file_entry.modified.is_some());
    assert!(file_entry.crc32.is_some());
    assert!(
        entries
            .iter()
            .find(|e| e.name == "资料/空目录/")
            .unwrap()
            .is_dir()
    );

    let target = tmp.path().join("out");
    let summary = backend()
        .extract(
            &output,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert!(summary.files_written >= 3);
    assert_eq!(read_file(&target.join("资料/readme.md")), README.as_bytes());
    assert_eq!(
        read_file(&target.join("资料/文档/报告 第1期.txt")),
        REPORT.repeat(100).as_bytes()
    );
    assert_eq!(read_file(&target.join("资料/空文件.txt")), b"");
    assert!(target.join("资料/空目录").is_dir());
    assert!(!has_tmp_leftover(tmp.path()));

    // 创建后重新测试完整性
    backend().test(&output, &TaskContext::new()).unwrap();
}

#[test]
fn compression_levels_store_and_deflate() {
    let tmp = tempfile::tempdir().unwrap();
    let content = "mzip 压缩等级测试数据 compress level sample\n".repeat(500);
    let src = tmp.path().join("data.txt");
    write_file(&src, content.as_bytes());

    for level in [
        CompressionLevel::Store,
        CompressionLevel::Fast,
        CompressionLevel::Normal,
        CompressionLevel::Maximum,
    ] {
        let output = tmp.path().join(format!("{level:?}.zip"));
        backend()
            .create(
                &output,
                std::slice::from_ref(&src),
                &create_opts(OverwritePolicy::Overwrite, level),
                &TaskContext::new(),
            )
            .unwrap();

        let entries = backend().list(&output).unwrap();
        let entry = entries.iter().find(|e| e.name == "data.txt").unwrap();
        if level == CompressionLevel::Store {
            assert_eq!(entry.compressed_size, entry.size, "Store 不应压缩");
        } else {
            assert!(entry.compressed_size < entry.size, "{level:?} 应减小体积");
        }

        let target = tmp.path().join(format!("out-{level:?}"));
        backend()
            .extract(
                &output,
                &target,
                &extract_opts(OverwritePolicy::Skip),
                &TaskContext::new(),
            )
            .unwrap();
        assert_eq!(
            read_file(&target.join("data.txt")),
            content.as_bytes(),
            "{level:?} 内容应一致"
        );
    }
}

#[test]
fn extract_blocks_path_traversal() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("evil.zip");
    craft_archive(
        &archive,
        &[
            ("../evil.txt", b"evil"),
            ("/abs.txt", b"abs"),
            ("a/../../up.txt", b"up"),
            (r"..\win-evil.txt", b"win"),
            ("ok.txt", b"ok"),
            ("正常/文件.txt", b"good"),
        ],
    );

    let target = tmp.path().join("target");
    let summary = backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();

    // 恶意条目全部被拒且未逃出目标目录
    assert!(!tmp.path().join("evil.txt").exists());
    assert!(!tmp.path().join("up.txt").exists());
    assert!(!tmp.path().join("win-evil.txt").exists());
    assert!(!tmp.path().join("abs.txt").exists());
    assert_eq!(
        summary.skipped.len(),
        4,
        "四个恶意条目应被跳过：{:?}",
        summary.skipped
    );
    assert_eq!(summary.files_written, 2);
    assert_eq!(read_file(&target.join("ok.txt")), b"ok");
    assert_eq!(read_file(&target.join("正常/文件.txt")), b"good");
}

#[test]
fn extract_duplicate_entry_names_collapse_to_last() {
    // zip 6.0 读取端把归档内重名条目折叠为最后一条（上游行为，见 lib.rs 限制说明）。
    // 同名冲突策略针对的是“解压目标磁盘上已存在同名文件”的场景，
    // 由 extract_existing_file_policy_and_ask_error 覆盖。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("dup.zip");
    craft_raw_stored(&archive, &[("dup.txt", b"first"), ("dup.txt", b"second")]);

    let entries = backend().list(&archive).unwrap();
    assert_eq!(entries.len(), 1, "读取端折叠重名条目");

    for policy in [OverwritePolicy::Skip, OverwritePolicy::AutoRename] {
        let target = tmp.path().join(format!("out-{policy:?}"));
        let summary = backend()
            .extract(
                &archive,
                &target,
                &extract_opts(policy),
                &TaskContext::new(),
            )
            .unwrap();
        assert_eq!(
            read_file(&target.join("dup.txt")),
            b"second",
            "最后一条生效"
        );
        assert!(!target.join("dup (2).txt").exists());
        assert_eq!(summary.files_written, 1);
    }
}

#[test]
fn create_duplicate_input_names_follow_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let d1 = tmp.path().join("d1");
    let d2 = tmp.path().join("d2");
    write_file(&d1.join("a.txt"), b"one");
    write_file(&d2.join("a.txt"), b"two");

    // 默认（Ask）等策略：明确报错，交给上层决策
    for policy in [
        OverwritePolicy::Ask,
        OverwritePolicy::Skip,
        OverwritePolicy::Overwrite,
    ] {
        let err = backend()
            .create(
                &tmp.path().join("x.zip"),
                &[d1.join("a.txt"), d2.join("a.txt")],
                &create_opts(policy, CompressionLevel::Normal),
                &TaskContext::new(),
            )
            .unwrap_err();
        assert!(
            matches!(err, MzipError::InvalidInput { .. }),
            "{policy:?}: {err}"
        );
    }

    // AutoRename：第二条自动改名
    let output = tmp.path().join("renamed.zip");
    backend()
        .create(
            &output,
            &[d1.join("a.txt"), d2.join("a.txt")],
            &create_opts(OverwritePolicy::AutoRename, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let names: Vec<String> = backend()
        .list(&output)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"a.txt".to_string()));
    assert!(names.contains(&"a (2).txt".to_string()));

    let target = tmp.path().join("out");
    backend()
        .extract(
            &output,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("a.txt")), b"one");
    assert_eq!(read_file(&target.join("a (2).txt")), b"two");
}

#[test]
fn extract_existing_file_policy_and_ask_error() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("a.zip");
    craft_archive(&archive, &[("f.txt", b"new")]);

    let target = tmp.path().join("t");
    write_file(&target.join("f.txt"), b"old");

    // Ask 未解析 → 错误
    let err = backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Ask),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::OverwriteUnresolved { .. }));

    // Skip → 保留旧内容
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("f.txt")), b"old");

    // Overwrite → 新内容
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("f.txt")), b"new");

    // AutoRename → 旧内容 + 新文件
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::AutoRename),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("f.txt")), b"new");
    assert_eq!(read_file(&target.join("f (2).txt")), b"new");
}

#[test]
fn create_output_conflict_policies() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("s.txt");
    write_file(&src, b"v1");
    let output = tmp.path().join("out.zip");

    backend()
        .create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let original = read_file(&output);

    // Ask → 错误
    write_file(&src, b"v2-longer-content");
    assert!(matches!(
        backend().create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::Ask, CompressionLevel::Normal),
            &TaskContext::new()
        ),
        Err(MzipError::OverwriteUnresolved { .. })
    ));

    // Skip → 成功且内容不变
    backend()
        .create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::Skip, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&output), original);

    // Overwrite → 替换为新内容
    backend()
        .create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    assert_ne!(read_file(&output), original);
    backend().test(&output, &TaskContext::new()).unwrap();

    // AutoRename → 新文件 + 原文件保留
    backend()
        .create(
            &output,
            std::slice::from_ref(&src),
            &create_opts(OverwritePolicy::AutoRename, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(
        read_file(&output),
        read_file(&tmp.path().join("out (2).zip"))
    );
    assert!(!has_tmp_leftover(tmp.path()));
}

#[test]
fn cancel_during_create_cleans_temp_and_output() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    for i in 0..5 {
        write_file(&src.join(format!("f{i}.bin")), &vec![7u8; 64 * 1024]);
    }
    let output = tmp.path().join("canceled.zip");

    let token = CancelToken::new();
    let sink: ProgressSink = {
        let token = token.clone();
        Arc::new(move |_: &Progress| {
            token.cancel();
        })
    };
    let ctx = TaskContext::with(sink, token);

    let err = backend()
        .create(
            &output,
            &[src],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &ctx,
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled));
    assert!(!output.exists(), "取消后不应留下半成品压缩包");
    assert!(!has_tmp_leftover(tmp.path()), "取消后不应留下临时文件");
}

#[test]
fn cancel_during_extract_returns_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("many.zip");
    let entries: Vec<(String, Vec<u8>)> = (0..6)
        .map(|i| (format!("f{i}.bin"), vec![9u8; 64 * 1024]))
        .collect();
    craft_archive(
        &archive,
        &entries
            .iter()
            .map(|(n, c)| (n.as_str(), c.as_slice()))
            .collect::<Vec<_>>(),
    );

    let target = tmp.path().join("out");
    let token = CancelToken::new();
    let sink: ProgressSink = {
        let token = token.clone();
        Arc::new(move |_: &Progress| {
            token.cancel();
        })
    };
    let ctx = TaskContext::with(sink, token);

    let err = backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &ctx,
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled));
    assert!(!has_tmp_leftover(tmp.path()));
}

#[test]
fn verify_detects_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("stored.zip");
    craft_raw_stored(&archive, &[("data.bin", &vec![b'A'; 400])]);

    // 翻转数据区中部一个字节（Stored 条目：数据区即原始内容）
    let mut bytes = fs::read(&archive).unwrap();
    bytes[200] ^= 0xFF;
    fs::write(&archive, bytes).unwrap();

    let err = backend().test(&archive, &TaskContext::new()).unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidArchive { .. }),
        "应报告损坏：{err}"
    );

    let target = tmp.path().join("out");
    let err = backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidArchive { .. }),
        "解压也应报告损坏：{err}"
    );
}

#[test]
fn not_found_and_invalid_archive_errors() {
    let tmp = tempfile::tempdir().unwrap();

    let err = backend().list(&tmp.path().join("missing.zip")).unwrap_err();
    assert!(matches!(err, MzipError::NotFound { .. }));

    let bogus = tmp.path().join("bogus.zip");
    write_file(&bogus, b"this is not a zip file at all........");
    let err = backend().list(&bogus).unwrap_err();
    assert!(matches!(err, MzipError::InvalidArchive { .. }));

    let err = backend()
        .extract(
            &bogus,
            &tmp.path().join("o"),
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::InvalidArchive { .. }));

    let err = backend().test(&bogus, &TaskContext::new()).unwrap_err();
    assert!(matches!(err, MzipError::InvalidArchive { .. }));
}

#[test]
fn zip64_entries_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    // 用 large_file 强制 ZIP64 结构（小数据也应能读）
    let archive = tmp.path().join("z64.zip");
    let file = fs::File::create(&archive).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().large_file(true);
    writer.start_file("大文件.bin", opts).unwrap();
    writer.write_all(&vec![0xAB; 100_000]).unwrap();
    writer.start_file("nested/small.txt", opts).unwrap();
    writer.write_all(b"zip64 nested").unwrap();
    writer.finish().unwrap();

    let entries = backend().list(&archive).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].size, 100_000);

    let target = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("大文件.bin")), vec![0xAB; 100_000]);
    assert_eq!(
        read_file(&target.join("nested").join("small.txt")),
        b"zip64 nested"
    );
    backend().test(&archive, &TaskContext::new()).unwrap();
}

#[test]
fn safety_limits_reject_bombs() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("many.zip");
    craft_archive(
        &archive,
        &[
            ("a.bin", &[1u8; 100]),
            ("b.bin", &[2u8; 100]),
            ("c.bin", &[3u8; 100]),
        ],
    );

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entries: Some(2),
        ..SafetyLimits::default()
    };
    let err = backend()
        .extract(&archive, &tmp.path().join("o1"), &opts, &TaskContext::new())
        .unwrap_err();
    assert!(matches!(err, MzipError::LimitExceeded { .. }));

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_total_size: Some(50),
        ..SafetyLimits::default()
    };
    let err = backend()
        .extract(&archive, &tmp.path().join("o2"), &opts, &TaskContext::new())
        .unwrap_err();
    assert!(matches!(err, MzipError::LimitExceeded { .. }));
}

#[test]
fn empty_archive_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("empty.zip");
    backend()
        .create(
            &output,
            &[],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    assert_eq!(backend().list(&output).unwrap(), Vec::new());
    let summary = backend()
        .extract(
            &output,
            &tmp.path().join("o"),
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary, mzip_core::backend::ExtractSummary::default());
    backend().test(&output, &TaskContext::new()).unwrap();
}

#[test]
fn keep_empty_dirs_false_cleans_empty_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("t");
    write_file(&src.join("有内容/f.txt"), b"x");
    fs::create_dir_all(src.join("空目录/嵌套空")).unwrap();

    let output = tmp.path().join("dirs.zip");
    backend()
        .create(
            &output,
            &[src],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.keep_empty_dirs = false;
    let target = tmp.path().join("out");
    backend()
        .extract(&output, &target, &opts, &TaskContext::new())
        .unwrap();
    assert!(target.join("t/有内容/f.txt").is_file());
    assert!(!target.join("t/空目录").exists(), "空目录应被清理");
}

#[test]
#[cfg(unix)]
fn symlink_entries_roundtrip_unix() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("link-src.txt");
    write_file(&src, b"target");

    // 创建包含符号链接的归档
    let link = tmp.path().join("alias.txt");
    std::os::unix::fs::symlink("link-src.txt", &link).unwrap();
    let output = tmp.path().join("link.zip");
    backend()
        .create(
            &output,
            &[src, link],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    let entries = backend().list(&output).unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e.name == "alias.txt" && e.kind == mzip_core::entry::EntryKind::Symlink)
    );

    let target = tmp.path().join("out");
    backend()
        .extract(
            &output,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("link-src.txt")), b"target");
    assert_eq!(
        fs::read_link(target.join("alias.txt")).unwrap(),
        Path::new("link-src.txt")
    );
}

#[test]
#[cfg(windows)]
fn symlink_entries_saved_as_text_on_windows() {
    let tmp = tempfile::tempdir().unwrap();
    // 构造带符号链接标志的条目（zip crate 负责 S_IFLNK 外部属性）
    let archive = tmp.path().join("link.zip");
    let file = fs::File::create(&archive).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .add_symlink("alias.txt", "inner.txt", SimpleFileOptions::default())
        .unwrap();
    writer.finish().unwrap();

    let entries = backend().list(&archive).unwrap();
    assert_eq!(entries[0].kind, mzip_core::entry::EntryKind::Symlink);

    let target = tmp.path().join("out");
    let summary = backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("alias.txt")), b"inner.txt");
    assert!(
        summary
            .skipped
            .iter()
            .any(|s| s.name == "alias.txt" && s.reason.contains("文本文件"))
    );
}

#[test]
fn create_reports_missing_input() {
    let tmp = tempfile::tempdir().unwrap();
    let err = backend()
        .create(
            &tmp.path().join("x.zip"),
            &[tmp.path().join("不存在.txt")],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::NotFound { .. }));
}

#[test]
fn progress_reports_totals_and_current_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("p.zip");
    craft_archive(&archive, &[("one.txt", b"12345"), ("two.txt", b"67890")]);

    let seen = Arc::new(Mutex::new(Vec::<Progress>::new()));
    let sink: ProgressSink = {
        let seen = seen.clone();
        Arc::new(move |p: &Progress| seen.lock().unwrap().push(p.clone()))
    };
    let target = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::with(sink, CancelToken::new()),
        )
        .unwrap();

    let seen = seen.lock().unwrap();
    let extracting: Vec<&Progress> = seen
        .iter()
        .filter(|p| p.phase == mzip_core::progress::ProgressPhase::Extracting)
        .collect();
    assert_ne!(extracting.len(), 0);
    assert!(extracting.iter().all(|p| p.entries_total == Some(2)));
    assert!(extracting.iter().all(|p| p.bytes_total == Some(10)));
    assert!(
        extracting
            .iter()
            .any(|p| p.current.as_deref() == Some("two.txt"))
    );
    assert!(
        seen.iter()
            .any(|p| p.phase == mzip_core::progress::ProgressPhase::Finalizing)
    );
}

#[test]
fn extract_creates_target_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("a.zip");
    craft_archive(&archive, &[("f.txt", b"1")]);
    let deep = tmp.path().join("a/b/c/d");
    backend()
        .extract(
            &archive,
            &deep,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert!(deep.join("f.txt").is_file());
}

#[test]
fn extract_rejects_forged_size_bomb_by_actual_entry_output() {
    // 声明 1 KiB、实际 600 KiB：预检依赖的声明大小不可信，
    // 单条目实际上限必须在写入过程中拦下。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("forged.zip");
    craft_archive(&archive, &[("bomb.bin", &compressible(600))]);
    lie_uncompressed_sizes(&archive, 1024);

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entry_output: Some(300 * 1024),
        ..SafetyLimits::default()
    };
    let target = tmp.path().join("out");
    let err = assert_limited_clean(&archive, &target, &opts);
    assert!(err.to_string().contains("bomb.bin"), "{err}");
    assert!(!target.join("bomb.bin").exists(), "不得留下部分目标文件");
}

#[test]
fn extract_rejects_forged_size_bomb_by_actual_total_output() {
    // 单条目不设限、只靠任务累计实际上限也应拦下伪造头部的炸弹。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("forged-total.zip");
    craft_archive(&archive, &[("bomb.bin", &compressible(600))]);
    lie_uncompressed_sizes(&archive, 1024);

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entry_output: None,
        max_total_output: Some(300 * 1024),
        ..SafetyLimits::default()
    };
    let target = tmp.path().join("out");
    assert_limited_clean(&archive, &target, &opts);
    assert!(!target.join("bomb.bin").exists());
}

#[test]
fn extract_enforces_actual_entry_output_on_honest_archive() {
    // 头部诚实的归档同样受实际上限约束：上限与声明大小无关。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("honest.zip");
    craft_archive(&archive, &[("big.bin", &compressible(600))]);

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entry_output: Some(300 * 1024),
        ..SafetyLimits::default()
    };
    let target = tmp.path().join("out");
    assert_limited_clean(&archive, &target, &opts);
    assert!(!target.join("big.bin").exists());
}

#[test]
fn extract_enforces_actual_total_output_across_entries() {
    // 累计上限跨条目计数：第一条完成后，第二条中途超限；
    // 已完整写入的文件保留，超限条目不得留下部分目标文件。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("two.zip");
    craft_archive(
        &archive,
        &[("a.bin", &vec![b'x'; 1000]), ("b.bin", &compressible(600))],
    );

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entry_output: Some(1024 * 1024), // 单条目不触发
        max_total_output: Some(300 * 1024),
        ..SafetyLimits::default()
    };
    let target = tmp.path().join("out");
    let err = assert_limited_clean(&archive, &target, &opts);
    assert!(err.to_string().contains("b.bin"), "{err}");
    assert_eq!(read_file(&target.join("a.bin")), vec![b'x'; 1000]);
    assert!(!target.join("b.bin").exists());
}

#[test]
fn extract_enforces_output_cap_on_symlink_payload() {
    // 符号链接目标载荷在读取阶段就受限（Unix 读入内存 / Windows 存文本前）。
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("link.zip");
    let file = fs::File::create(&archive).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .add_symlink("alias.txt", "t".repeat(4096), SimpleFileOptions::default())
        .unwrap();
    writer.finish().unwrap();

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.limits = SafetyLimits {
        max_entry_output: Some(1024),
        ..SafetyLimits::default()
    };
    let target = tmp.path().join("out");
    assert_limited_clean(&archive, &target, &opts);
    assert!(!target.join("alias.txt").exists());
}

/// 构造带目录子树的过滤测试样本。
fn filter_fixture(path: &Path) {
    craft_archive(
        path,
        &[
            ("a.txt", b"aaa"),
            ("d/b.txt", b"bbb"),
            ("d/sub/c.txt", b"ccc"),
            ("e.txt", b"eee"),
        ],
    );
}

/// 解压条目选择：只命中单文件时，其余条目既不解出也不计入 skipped，
/// 进度总量（条目数/字节数）基于命中集合。
#[test]
fn extract_entry_filter_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("sel.zip");
    filter_fixture(&archive);

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.entries = Some(vec!["d/b.txt".to_string()]);

    let seen = Arc::new(Mutex::new(Vec::<Progress>::new()));
    let sink: ProgressSink = {
        let seen = seen.clone();
        Arc::new(move |p: &Progress| seen.lock().unwrap().push(p.clone()))
    };
    let target = tmp.path().join("out");
    let summary = backend()
        .extract(
            &archive,
            &target,
            &opts,
            &TaskContext::with(sink, CancelToken::new()),
        )
        .unwrap();

    assert_eq!(summary.files_written, 1);
    assert!(summary.skipped.is_empty(), "被过滤条目不计入 skipped");
    assert_eq!(summary.bytes_written, 3);
    assert_eq!(read_file(&target.join("d/b.txt")), b"bbb");
    // 未命中条目不影响其余解压：根本不落盘
    assert!(!target.join("a.txt").exists());
    assert!(!target.join("d/sub/c.txt").exists());
    assert!(!target.join("e.txt").exists());

    // 进度总量基于命中集合：1 个条目、3 字节
    let seen = seen.lock().unwrap();
    let extracting: Vec<&Progress> = seen
        .iter()
        .filter(|p| p.phase == mzip_core::progress::ProgressPhase::Extracting)
        .collect();
    assert_ne!(extracting.len(), 0);
    assert!(extracting.iter().all(|p| p.entries_total == Some(1)));
    assert!(extracting.iter().all(|p| p.bytes_total == Some(3)));
}

/// 目录选择器（带与不带尾部 `/` 两种写法）命中整棵子树。
#[test]
fn extract_entry_filter_directory_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    for (label, selector) in [("no-slash", "d"), ("trailing-slash", "d/")] {
        let archive = tmp.path().join(format!("{label}.zip"));
        filter_fixture(&archive);

        let mut opts = extract_opts(OverwritePolicy::Skip);
        opts.entries = Some(vec![selector.to_string()]);
        let target = tmp.path().join(format!("out-{label}"));
        let summary = backend()
            .extract(&archive, &target, &opts, &TaskContext::new())
            .unwrap();

        assert_eq!(summary.files_written, 2, "{label}: 应解出子树两个文件");
        assert_eq!(read_file(&target.join("d/b.txt")), b"bbb");
        assert_eq!(read_file(&target.join("d/sub/c.txt")), b"ccc");
        assert!(!target.join("a.txt").exists());
        assert!(!target.join("e.txt").exists());
    }
}

/// 空选择集解出 0 个条目；空字符串选择器等于整包。
#[test]
fn extract_entry_filter_empty_selection_and_empty_selector() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("sel.zip");
    filter_fixture(&archive);

    // 空列表 = 0 条目
    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.entries = Some(vec![]);
    let target = tmp.path().join("out-empty");
    let summary = backend()
        .extract(&archive, &target, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary, mzip_core::backend::ExtractSummary::default());
    assert!(target.is_dir());
    assert!(fs::read_dir(&target).unwrap().next().is_none());

    // Some([""]) = 整包
    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.entries = Some(vec![String::new()]);
    let target = tmp.path().join("out-all");
    let summary = backend()
        .extract(&archive, &target, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 4);
}

/// 声明值预检基于命中集合：3 条目的包在只选 1 条时不应触发条目数上限。
#[test]
fn extract_entry_filter_limits_apply_to_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("sel.zip");
    filter_fixture(&archive);

    let mut opts = extract_opts(OverwritePolicy::Skip);
    opts.entries = Some(vec!["a.txt".to_string()]);
    opts.limits = SafetyLimits {
        max_entries: Some(2),
        ..SafetyLimits::default()
    };
    let summary = backend()
        .extract(
            &archive,
            &tmp.path().join("out"),
            &opts,
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 1);
}

/// 删除单个条目后：list 中消失、其余条目仍在且可正常解压。
#[test]
fn remove_entries_drops_single_entry_and_keeps_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm.zip");
    filter_fixture(&archive);

    backend()
        .remove_entries(
            &archive,
            &["d/b.txt".to_string()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(!names.contains(&"d/b.txt".to_string()));
    assert!(names.contains(&"a.txt".to_string()));
    assert!(names.contains(&"d/sub/c.txt".to_string()));
    assert!(names.contains(&"e.txt".to_string()));

    backend().test(&archive, &TaskContext::new()).unwrap();
    let target = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &target,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&target.join("d/sub/c.txt")), b"ccc");
    assert!(!target.join("d/b.txt").exists());
    assert!(!has_tmp_leftover(tmp.path()));
}

/// 删除目录子树（带与不带尾部 `/` 两种写法）。
#[test]
fn remove_entries_drops_directory_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    for (label, selector) in [("no-slash", "d"), ("trailing-slash", "d/")] {
        let archive = tmp.path().join(format!("rm-{label}.zip"));
        filter_fixture(&archive);

        backend()
            .remove_entries(&archive, &[selector.to_string()], None, &TaskContext::new())
            .unwrap();

        let names: Vec<String> = backend()
            .list(&archive)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(
            !names.iter().any(|n| n == "d/b.txt" || n == "d/sub/c.txt"),
            "{label}: 子树应全部删除：{names:?}"
        );
        assert!(names.contains(&"a.txt".to_string()));
        assert!(names.contains(&"e.txt".to_string()));
        backend().test(&archive, &TaskContext::new()).unwrap();
    }
}

/// 删除不存在的条目：静默忽略（幂等），压缩包保持有效且不变。
#[test]
fn remove_entries_unknown_names_are_ignored_idempotently() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm.zip");
    filter_fixture(&archive);
    let before: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();

    backend()
        .remove_entries(
            &archive,
            &["不存在.txt".to_string(), "d/不存在.bin".to_string()],
            None,
            &TaskContext::new(),
        )
        .unwrap();

    let after: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(before, after);
    backend().test(&archive, &TaskContext::new()).unwrap();
}

/// 删除全部条目后仍是有效的空压缩包。
#[test]
fn remove_entries_all_leaves_valid_empty_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm-all.zip");
    filter_fixture(&archive);

    backend()
        .remove_entries(&archive, &[String::new()], None, &TaskContext::new())
        .unwrap();
    assert_eq!(backend().list(&archive).unwrap(), Vec::new());
    backend().test(&archive, &TaskContext::new()).unwrap();
    let summary = backend()
        .extract(
            &archive,
            &tmp.path().join("out"),
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary, mzip_core::backend::ExtractSummary::default());
}

/// 取消删除：原压缩包逐字节保持、无临时文件残留。
#[test]
fn remove_entries_cancel_keeps_original_and_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm.zip");
    filter_fixture(&archive);
    let original = read_file(&archive);

    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(Arc::new(|_: &Progress| {}), token);
    let err = backend()
        .remove_entries(&archive, &["a.txt".to_string()], None, &ctx)
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled));

    assert_eq!(read_file(&archive), original, "取消不得破坏原压缩包");
    backend().test(&archive, &TaskContext::new()).unwrap();
    assert!(!has_tmp_leftover(tmp.path()), "取消后不应留下临时文件");
}

// ---------------------------------------------------------------------------
// P1-3 AES 加密 / P1-5 注释与扩展时间戳
// ---------------------------------------------------------------------------

/// AES 加密创建 + 解密往返：条目标记加密、无密码/错密码错误分类、
/// 正密码内容一致；压缩等级照常生效。
#[test]
fn aes_create_and_extract_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let text = "mzip AES 机密内容";
    let binary: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    write_file(&src.join("机密.txt"), text.as_bytes());
    write_file(&src.join("数据.bin"), &binary);

    let archive = tmp.path().join("加密.zip");
    let options = CreateOptions {
        password: Some("p@ss-中文".to_owned()),
        level: CompressionLevel::Maximum,
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend()
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    // 列举无需密码（ZIP AES 不加密元数据），文件条目带加密标记。
    let entries = backend().list(&archive).unwrap();
    let secret = entries
        .iter()
        .find(|e| e.name == "src/机密.txt")
        .expect("机密.txt 存在");
    assert!(secret.is_encrypted, "加密条目应标记 is_encrypted");
    assert_eq!(secret.size, text.len() as u64);

    assert!(matches!(
        backend().test(&archive, &TaskContext::new()),
        Err(MzipError::PasswordRequired { .. })
    ));
    assert!(matches!(
        backend().test_with_password(&archive, Some("wrong"), &TaskContext::new()),
        Err(MzipError::WrongPassword)
    ));
    backend()
        .test_with_password(&archive, Some("p@ss-中文"), &TaskContext::new())
        .unwrap();

    // 无密码：PasswordRequired。
    let out = tmp.path().join("out1");
    let err = backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::PasswordRequired { .. }),
        "got: {err:?}"
    );

    // 错误密码：WrongPassword。
    let out = tmp.path().join("out2");
    let mut wrong = extract_opts(OverwritePolicy::Overwrite);
    wrong.password = Some("wrong".to_owned());
    let err = backend()
        .extract(&archive, &out, &wrong, &TaskContext::new())
        .unwrap_err();
    assert!(matches!(err, MzipError::WrongPassword), "got: {err:?}");

    // 正密码：内容一致。
    let out = tmp.path().join("out3");
    let mut good = extract_opts(OverwritePolicy::Overwrite);
    good.password = Some("p@ss-中文".to_owned());
    let summary = backend()
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 2);
    assert_eq!(fs::read_to_string(out.join("src/机密.txt")).unwrap(), text);
    assert_eq!(fs::read(out.join("src/数据.bin")).unwrap(), binary);

    // 压缩在加密之前生效：4096 字节规律数据压缩后远小于明文。
    assert!(
        fs::metadata(&archive).unwrap().len() < binary.len() as u64,
        "AES 模式下压缩等级应照常生效"
    );
}

/// AES 加密 + 部分提取（条目过滤）与密码组合。
#[test]
fn aes_extract_supports_entry_filter() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let binary: Vec<u8> = (0..2048u32).map(|i| (i % 241) as u8).collect();
    write_file(&src.join("a.txt"), b"aaa");
    write_file(&src.join("数据.bin"), &binary);

    let archive = tmp.path().join("加密.zip");
    let options = CreateOptions {
        password: Some("pw".to_owned()),
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend()
        .create(&archive, &[src], &options, &TaskContext::new())
        .unwrap();

    let mut opts = extract_opts(OverwritePolicy::Overwrite);
    opts.password = Some("pw".to_owned());
    opts.entries = Some(vec!["src/数据.bin".to_owned()]);
    let out = tmp.path().join("out");
    let summary = backend()
        .extract(&archive, &out, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 1);
    assert_eq!(fs::read(out.join("src/数据.bin")).unwrap(), binary);
    assert!(!out.join("src/a.txt").exists());
}

/// 手工构造传统 ZipCrypto（Stored）加密条目：验证读取端兼容与
/// 密码校验路径。
#[allow(clippy::cast_possible_truncation)] // ZIP 头部字段宽度固定，测试数据远小于上限
#[allow(clippy::too_many_lines)] // 逐字段手工构造 ZipCrypto 头，拆分反而难读
fn craft_zipcrypto_stored(path: &Path, name: &str, content: &[u8], password: &[u8]) {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    // PKZIP 传统加密（与 zip crate 的 zipcrypto 实现同构）。
    struct Keys([u32; 3]);
    impl Keys {
        fn new(password: &[u8]) -> Self {
            let mut k = Keys([0x1234_5678, 0x2345_6789, 0x3456_7890]);
            for &b in password {
                k.update(b);
            }
            k
        }
        /// CRC32 单字节步进（表驱动版本的表外等价实现，测试数据小）。
        fn crc32_step(crc: u32, b: u8) -> u32 {
            let mut c = (crc & 0xFF) ^ u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
            (crc >> 8) ^ c
        }
        fn update(&mut self, b: u8) {
            self.0[0] = Self::crc32_step(self.0[0], b);
            self.0[1] = self.0[1]
                .wrapping_add(self.0[0] & 0xFF)
                .wrapping_mul(0x0808_8405)
                .wrapping_add(1);
            self.0[2] = Self::crc32_step(self.0[2], (self.0[1] >> 24) as u8);
        }
        fn stream_byte(&self) -> u8 {
            let temp = ((self.0[2] & 0xFFFF) as u16) | 2;
            (((u32::from(temp).wrapping_mul(u32::from(temp ^ 1))) >> 8) & 0xFF) as u8
        }
        fn encrypt(&mut self, plain: &[u8]) -> Vec<u8> {
            plain
                .iter()
                .map(|&p| {
                    let c = self.stream_byte() ^ p;
                    self.update(p);
                    c
                })
                .collect()
        }
    }

    let crc = crc32(content);
    // 12 字节加密头：前 11 字节随机，末字节为 CRC 高位（PKZIP 2.0 校验）。
    let mut header = vec![0x5Au8; 12];
    header[11] = (crc >> 24) as u8;
    let mut keys = Keys::new(password);
    let payload = keys.encrypt(&header);
    let data_cipher = keys.encrypt(content);
    let payload_len = (payload.len() + data_cipher.len()) as u32;

    let put16 = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
    let put32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());

    let mut out = Vec::new();
    let offset = 0u32;
    put32(&mut out, 0x0403_4B50); // 本地文件头
    put16(&mut out, 20); // 版本
    put16(&mut out, 0x0800 | 0x0001); // UTF-8 + 加密标志
    put16(&mut out, 0); // Stored
    put16(&mut out, 0); // 时间
    put16(&mut out, 0x0021); // 日期 1980-01-01
    put32(&mut out, crc);
    put32(&mut out, payload_len); // 压缩大小 = 12 头 + 密文
    put32(&mut out, content.len() as u32);
    put16(&mut out, name.len() as u16);
    put16(&mut out, 0); // extra 长度
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&data_cipher);

    let cd_offset = out.len() as u32;
    let mut central = Vec::new();
    put32(&mut central, 0x0201_4B50);
    put16(&mut central, 20);
    put16(&mut central, 20);
    put16(&mut central, 0x0800 | 0x0001);
    put16(&mut central, 0);
    put16(&mut central, 0);
    put16(&mut central, 0x0021);
    put32(&mut central, crc);
    put32(&mut central, payload_len);
    put32(&mut central, content.len() as u32);
    put16(&mut central, name.len() as u16);
    put16(&mut central, 0);
    put16(&mut central, 0);
    put16(&mut central, 0);
    put16(&mut central, 0);
    put32(&mut central, 0);
    put32(&mut central, offset);
    central.extend_from_slice(name.as_bytes());
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    put32(&mut out, 0x0605_4B50);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, 1);
    put16(&mut out, 1);
    put32(&mut out, cd_size);
    put32(&mut out, cd_offset);
    put16(&mut out, 0);
    fs::write(path, out).unwrap();
}

/// 传统 `ZipCrypto` 归档：提供密码可解出，错误密码被拒绝。
#[test]
fn zipcrypto_archive_reads_with_password() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("legacy.zip");
    let content = "legacy zipcrypto 内容";
    craft_zipcrypto_stored(&archive, "旧式.txt", content.as_bytes(), b"old-pass");

    // 未提供密码：PasswordRequired。
    let out = tmp.path().join("out1");
    let err = backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::PasswordRequired { .. }),
        "got: {err:?}"
    );

    // 正密码：内容一致。
    let out = tmp.path().join("out2");
    let mut good = extract_opts(OverwritePolicy::Overwrite);
    good.password = Some("old-pass".to_owned());
    backend()
        .extract(&archive, &out, &good, &TaskContext::new())
        .unwrap();
    assert_eq!(fs::read_to_string(out.join("旧式.txt")).unwrap(), content);
}

/// 归档注释：创建写入（含中文）、读取端可读回；超长注释被拒绝。
#[test]
fn archive_comment_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write_file(&src.join("a.txt"), b"a");

    let archive = tmp.path().join("注释.zip");
    let comment = "mzip 备份归档注释（中文）";
    let options = CreateOptions {
        comment: Some(comment.to_owned()),
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend()
        .create(
            &archive,
            std::slice::from_ref(&src),
            &options,
            &TaskContext::new(),
        )
        .unwrap();

    // 读取端（zip crate）读回归档注释。
    let file = fs::File::open(&archive).unwrap();
    let zip = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
    assert_eq!(zip.comment(), comment.as_bytes());

    // 无注释创建：注释为空。
    let plain = tmp.path().join("无注释.zip");
    let no_comment = CreateOptions {
        comment: None,
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend()
        .create(
            &plain,
            std::slice::from_ref(&src),
            &no_comment,
            &TaskContext::new(),
        )
        .unwrap();
    let file = fs::File::open(&plain).unwrap();
    let zip = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
    assert_eq!(zip.comment(), b"");

    // 超过 65535 字节的注释：InvalidInput。
    let big = tmp.path().join("big.zip");
    let options = CreateOptions {
        comment: Some("x".repeat(65536)),
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    let err = backend()
        .create(&big, &[src], &options, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
}

/// 扩展时间戳：create 为带 mtime 的条目写 Info-ZIP UT extra
///（Unix 秒全精度），读取端 DOS 时间非空兜底。
#[test]
fn extended_timestamp_written_for_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write_file(&src.join("时间戳.txt"), b"ts");
    let mtime_secs = fs::metadata(src.join("时间戳.txt"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let archive = tmp.path().join("时间戳.zip");
    backend()
        .create(
            &archive,
            &[src],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    // 读取端：UT extra 存在且值与源文件 mtime 一致。
    let file = fs::File::open(&archive).unwrap();
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
    let entry = zip.by_name("src/时间戳.txt").unwrap();
    let ut = entry
        .extra_data_fields()
        .find_map(|f| match f {
            zip::extra_fields::ExtraField::ExtendedTimestamp(ut) => Some(ut.mod_time()),
            zip::extra_fields::ExtraField::Ntfs(_) => None,
        })
        .expect("UT extra 字段应存在")
        .expect("UT extra 应带 mtime");
    assert_eq!(u64::from(ut), mtime_secs);
    // DOS 时间兜底非空（list 的 modified 字段来源）。
    assert!(entry.last_modified().is_some());
    drop(entry);

    // 后端 list：modified 非空。
    let listed = backend().list(&archive).unwrap();
    let e = listed.iter().find(|e| e.name == "src/时间戳.txt").unwrap();
    assert!(e.modified.is_some(), "list 侧 modified 应非空");
}

#[test]
fn extract_restores_file_modified_time() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let input = src.join("时间戳.txt");
    write_file(&input, b"ts");
    let expected = 1_600_000_000;
    mzip_core::path::restore_modified_time(&input, Some(expected)).unwrap();

    let archive = tmp.path().join("时间戳.zip");
    backend()
        .create(
            &archive,
            &[src],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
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

// ---------------------------------------------------------------------------
// P2-6 追加条目（add_entries）
// ---------------------------------------------------------------------------

/// 追加条目的默认选项（追加不涉及输出冲突策略，条目改名口径固定）。
fn add_opts() -> CreateOptions {
    CreateOptions {
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    }
}

/// 追加单文件：原条目与新增条目都在、内容解出一致、包可通过校验。
#[test]
fn add_entries_appends_file_and_keeps_originals() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("add.zip");
    filter_fixture(&archive);

    let extra = tmp.path().join("新增.txt");
    write_file(&extra, b"new-content");

    backend()
        .add_entries(&archive, &[extra], &add_opts(), &TaskContext::new())
        .unwrap();

    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    for expected in ["a.txt", "d/b.txt", "d/sub/c.txt", "e.txt", "新增.txt"] {
        assert!(
            names.contains(&expected.to_string()),
            "{expected}: {names:?}"
        );
    }
    backend().test(&archive, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&out.join("新增.txt")), b"new-content");
    assert_eq!(read_file(&out.join("d/sub/c.txt")), b"ccc");
    assert!(!has_tmp_leftover(tmp.path()));
}

/// 追加目录：整棵子树入包，条目名以目录名为根（与 create 一致）。
#[test]
fn add_entries_appends_directory_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("add-dir.zip");
    filter_fixture(&archive);

    let dir = tmp.path().join("资料");
    write_file(&dir.join("说明.md"), b"docs");
    write_file(&dir.join("子目录/图.png"), b"png-bytes");

    backend()
        .add_entries(&archive, &[dir], &add_opts(), &TaskContext::new())
        .unwrap();

    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    for expected in ["资料/", "资料/说明.md", "资料/子目录/图.png", "a.txt"] {
        assert!(
            names.contains(&expected.to_string()),
            "{expected}: {names:?}"
        );
    }
    backend().test(&archive, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&out.join("资料/子目录/图.png")), b"png-bytes");
    assert_eq!(read_file(&out.join("a.txt")), b"aaa");
}

/// 空压缩包追加：结果只含新条目且仍为有效压缩包。
#[test]
fn add_entries_into_empty_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("empty.zip");
    // 先删空得到零条目的有效包（remove_entries 全删语义）
    filter_fixture(&archive);
    backend()
        .remove_entries(&archive, &[String::new()], None, &TaskContext::new())
        .unwrap();
    assert_eq!(backend().list(&archive).unwrap().len(), 0);

    let extra = tmp.path().join("首件.txt");
    write_file(&extra, b"first");
    backend()
        .add_entries(&archive, &[extra], &add_opts(), &TaskContext::new())
        .unwrap();

    let entries = backend().list(&archive).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "首件.txt");
    backend().test(&archive, &TaskContext::new()).unwrap();
    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&out.join("首件.txt")), b"first");
}

/// 取消追加：原压缩包逐字节保持、无临时文件残留。
#[test]
fn add_entries_cancel_keeps_original_and_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("cancel.zip");
    filter_fixture(&archive);
    let original = read_file(&archive);

    let extra = tmp.path().join("大文件.bin");
    write_file(&extra, &vec![7u8; 64 * 1024]);

    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(Arc::new(|_: &Progress| {}), token);
    let err = backend()
        .add_entries(&archive, &[extra], &add_opts(), &ctx)
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled), "got: {err:?}");

    assert_eq!(read_file(&archive), original, "取消不得破坏原压缩包");
    backend().test(&archive, &TaskContext::new()).unwrap();
    assert!(!has_tmp_leftover(tmp.path()), "取消后不应留下临时文件");
}

/// 追加与删除组合：先加后删、先删后加，条目集合无残留。
#[test]
fn add_entries_composes_with_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("mix.zip");
    filter_fixture(&archive);

    let extra = tmp.path().join("临时.txt");
    write_file(&extra, b"temp");

    // 先加后删：删除刚加的条目 → 回到原始集合
    backend()
        .add_entries(&archive, &[extra], &add_opts(), &TaskContext::new())
        .unwrap();
    backend()
        .remove_entries(
            &archive,
            &["临时.txt".to_string()],
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(
        names,
        vec!["a.txt", "d/b.txt", "d/sub/c.txt", "e.txt"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
    );
    backend().test(&archive, &TaskContext::new()).unwrap();

    // 先删后加：删除 d/ 子树后追加新目录 → 新条目在、旧子树不在
    backend()
        .remove_entries(&archive, &["d".to_string()], None, &TaskContext::new())
        .unwrap();
    let dir = tmp.path().join("新目录");
    write_file(&dir.join("n.txt"), b"n");
    backend()
        .add_entries(&archive, &[dir], &add_opts(), &TaskContext::new())
        .unwrap();
    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(!names.iter().any(|n| n.starts_with("d/")), "{names:?}");
    assert!(names.contains(&"新目录/n.txt".to_string()), "{names:?}");
    assert!(names.contains(&"a.txt".to_string()));
    backend().test(&archive, &TaskContext::new()).unwrap();
}

/// 与原条目同名的新条目：自动改为 `name (2).ext`，原条目内容不变。
#[test]
fn add_entries_renames_conflicting_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("dup.zip");
    filter_fixture(&archive);

    let extra = tmp.path().join("a.txt");
    write_file(&extra, b"second-a");

    backend()
        .add_entries(&archive, &[extra], &add_opts(), &TaskContext::new())
        .unwrap();

    let names: Vec<String> = backend()
        .list(&archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"a.txt".to_string()), "{names:?}");
    assert!(names.contains(&"a (2).txt".to_string()), "{names:?}");
    backend().test(&archive, &TaskContext::new()).unwrap();

    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(read_file(&out.join("a.txt")), b"aaa", "原条目内容不受影响");
    assert_eq!(read_file(&out.join("a (2).txt")), b"second-a");
}

/// 注释：未提供注释时保留原归档注释，提供非空注释时替换。
#[test]
fn add_entries_preserves_comment_unless_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write_file(&src.join("a.txt"), b"a");
    let archive = tmp.path().join("注释.zip");
    let with_comment = CreateOptions {
        comment: Some("原注释".to_owned()),
        overwrite: OverwritePolicy::Overwrite,
        ..CreateOptions::default()
    };
    backend()
        .create(
            &archive,
            std::slice::from_ref(&src),
            &with_comment,
            &TaskContext::new(),
        )
        .unwrap();

    // 不带注释追加：注释保留。
    let extra = tmp.path().join("b.txt");
    write_file(&extra, b"b");
    backend()
        .add_entries(
            &archive,
            std::slice::from_ref(&extra),
            &add_opts(),
            &TaskContext::new(),
        )
        .unwrap();
    let file = fs::File::open(&archive).unwrap();
    let zip = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
    assert_eq!(zip.comment(), "原注释".as_bytes());

    // 带新注释追加：注释替换。
    let mut replaced = add_opts();
    replaced.comment = Some("新注释".to_owned());
    backend()
        .add_entries(&archive, &[extra], &replaced, &TaskContext::new())
        .unwrap();
    let file = fs::File::open(&archive).unwrap();
    let zip = zip::ZipArchive::new(std::io::BufReader::new(file)).unwrap();
    assert_eq!(zip.comment(), "新注释".as_bytes());
}

/// 输入不存在 / 空输入：返回明确错误且原包不变。
#[test]
fn add_entries_rejects_missing_input_and_empty_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("err.zip");
    filter_fixture(&archive);
    let original = read_file(&archive);

    let err = backend()
        .add_entries(&archive, &[], &add_opts(), &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );

    let missing = tmp.path().join("不存在.txt");
    let err = backend()
        .add_entries(&archive, &[missing], &add_opts(), &TaskContext::new())
        .unwrap_err();
    assert!(matches!(err, MzipError::NotFound { .. }), "got: {err:?}");

    assert_eq!(read_file(&archive), original);
}

// ---------- 包内编辑（rename / copy / move，edit.rs） ----------

/// 构造含目录树的压缩包：a.txt、d/b.txt、d/c/c.txt。
fn tree_archive(path: &std::path::Path) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"A").unwrap();
    std::fs::create_dir_all(dir.path().join("d/c")).unwrap();
    std::fs::write(dir.path().join("d/b.txt"), b"B").unwrap();
    std::fs::write(dir.path().join("d/c/c.txt"), b"C").unwrap();
    backend()
        .create(
            path,
            &[dir.path().join("a.txt"), dir.path().join("d")],
            &CreateOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
}

fn names(backend: &ZipBackend, archive: &std::path::Path) -> Vec<String> {
    backend
        .list(archive)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect()
}

#[test]
fn rename_file_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("r.zip");
    tree_archive(&archive);
    backend()
        .rename_entry(
            &archive,
            "a.txt",
            "a-renamed.txt",
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let list = names(&backend(), &archive);
    assert!(list.contains(&"a-renamed.txt".to_owned()));
    assert!(!list.contains(&"a.txt".to_owned()));
    // 其余条目不受影响
    assert!(list.contains(&"d/b.txt".to_owned()));
    assert!(list.contains(&"d/c/c.txt".to_owned()));
    backend().test(&archive, &TaskContext::new()).unwrap();
}

#[test]
fn rename_directory_entry_moves_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rd.zip");
    tree_archive(&archive);
    backend()
        .rename_entry(&archive, "d", "e", None, &TaskContext::new())
        .unwrap();
    let list = names(&backend(), &archive);
    assert!(list.contains(&"e/b.txt".to_owned()));
    assert!(list.contains(&"e/c/c.txt".to_owned()));
    assert!(!list.iter().any(|n| n.starts_with("d/")));
}

#[test]
fn rename_missing_entry_reports_error() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("rm.zip");
    tree_archive(&archive);
    let err = backend()
        .rename_entry(&archive, "nope.txt", "x.txt", None, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
    // 原包未被破坏
    let list = names(&backend(), &archive);
    assert!(list.contains(&"a.txt".to_owned()));
}

#[test]
fn rename_to_existing_name_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("re.zip");
    tree_archive(&archive);
    let err = backend()
        .rename_entry(&archive, "a.txt", "d/b.txt", None, &TaskContext::new())
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
}

#[test]
fn copy_entry_same_archive_creates_duplicate() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("c.zip");
    tree_archive(&archive);
    backend()
        .copy_entries(
            &archive,
            &archive,
            &["a.txt".to_owned()],
            Some("a-copy.txt"),
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let list = names(&backend(), &archive);
    assert!(list.contains(&"a.txt".to_owned()));
    assert!(list.contains(&"a-copy.txt".to_owned()));
    // 副本内容可读且一致
    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &ExtractOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(std::fs::read(out.join("a-copy.txt")).unwrap(), b"A");
}

#[test]
fn copy_directory_subtree_creates_duplicate_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("cd.zip");
    tree_archive(&archive);
    backend()
        .copy_entries(
            &archive,
            &archive,
            &["d".to_owned()],
            Some("d-copy"),
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let list = names(&backend(), &archive);
    assert!(list.contains(&"d-copy/b.txt".to_owned()));
    assert!(list.contains(&"d-copy/c/c.txt".to_owned()));
    assert!(list.contains(&"d/b.txt".to_owned()));
}

#[test]
fn move_entry_between_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src.zip");
    let dest = tmp.path().join("dest.zip");
    tree_archive(&src);
    // dest 先建一个只含 a.txt 的包，再移动 d 子树进去
    backend()
        .create(
            &dest,
            &[std::env::current_dir().unwrap().join("Cargo.toml")],
            &CreateOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
    backend()
        .move_entries(
            &src,
            &dest,
            &["d".to_owned()],
            None,
            None,
            &TaskContext::new(),
        )
        .unwrap();
    let dest_list = names(&backend(), &dest);
    assert!(dest_list.contains(&"d/b.txt".to_owned()));
    assert!(dest_list.contains(&"d/c/c.txt".to_owned()));
    // 源包内 d 子树已删除，a.txt 保留
    let src_list = names(&backend(), &src);
    assert!(!src_list.iter().any(|n| n.starts_with("d/")));
    assert!(src_list.contains(&"a.txt".to_owned()));
    backend().test(&dest, &TaskContext::new()).unwrap();
    backend().test(&src, &TaskContext::new()).unwrap();
}

// ---------- ZIP 分卷（volume.rs） ----------

#[test]
fn create_zip_volumes_and_read_back() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // 伪随机字节（避免被 deflate 压缩到单卷以内）
    let mut state = 0x1234_5678_u32;
    let payload: Vec<u8> = (0..600_000u32)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u8::try_from((state >> 24) & 0xff).unwrap()
        })
        .collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
    let base = tmp.path().join("v.zip");
    let options = CreateOptions {
        volume: Some(64 * 1024),
        ..CreateOptions::default()
    };
    backend()
        .create(
            &base,
            &[dir.path().join("big.bin")],
            &options,
            &TaskContext::new(),
        )
        .unwrap();
    // 单包已被切分：.001/.002… 存在，基名本身不存在
    assert!(!base.exists(), "单包应已被切分");
    let v1 = tmp.path().join("v.zip.001");
    assert!(v1.is_file(), "第一卷应存在");
    let mut volumes = vec![tmp.path().join("v.zip.001")];
    while let Some(last) = volumes.last() {
        let next = last.with_extension(format!("{:03}", volumes.len() + 1));
        if next.is_file() {
            volumes.push(next);
        } else {
            break;
        }
    }
    assert!(volumes.len() >= 5, "应切出多卷，实际 {}", volumes.len());

    // 列举 / 解压 / 测试按基名走分卷拼接
    let entries = backend().list(&base).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "big.bin");
    let out = tmp.path().join("out");
    backend()
        .extract(&base, &out, &ExtractOptions::default(), &TaskContext::new())
        .unwrap();
    assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), payload);
    backend().test(&base, &TaskContext::new()).unwrap();
}

#[test]
fn zip_volume_below_minimum_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let options = CreateOptions {
        volume: Some(64),
        ..CreateOptions::default()
    };
    let err = backend()
        .create(
            &tmp.path().join("t.zip"),
            &[dir.path().join("a.txt")],
            &options,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidInput { .. }),
        "got: {err:?}"
    );
}

// ---------- 输出字节数动态上报（bytes_written） ----------

/// 压缩中「压缩后」必须动态增长：进度快照里存在
/// `bytes_written` > 0 且尚未完成（`bytes_done` < `bytes_total`）的样本。
#[test]
fn create_reports_growing_output_bytes_mid_run() {
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // 伪随机数据（避免被压缩得太快看不到中间快照）
    let mut state = 0x1234_5678_u32;
    let payload: Vec<u8> = (0..400_000u32)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u8::try_from((state >> 24) & 0xff).unwrap()
        })
        .collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();

    let snapshots: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: ProgressSink = {
        let snapshots = Arc::clone(&snapshots);
        Arc::new(move |p: &Progress| {
            snapshots.lock().unwrap().push(p.clone());
        })
    };
    let ctx = TaskContext::with(sink, CancelToken::new());
    let output = tmp.path().join("out.zip");
    backend()
        .create(
            &output,
            &[dir.path().join("big.bin")],
            &CreateOptions::default(),
            &ctx,
        )
        .unwrap();

    let snaps = snapshots.lock().unwrap();
    let mid = snaps
        .iter()
        .any(|p| p.bytes_written > 0 && p.bytes_done < p.bytes_total.unwrap_or(u64::MAX));
    assert!(mid, "应有压缩中 bytes_written>0 的快照：{:?}", {
        let mut probe: Vec<(u64, u64)> = snaps
            .iter()
            .map(|p| (p.bytes_done, p.bytes_written))
            .collect();
        probe.truncate(6);
        probe
    });
    // 完成收尾时输出大小已接近最终产物（临时包字节 = 最终字节）
    let last_written = snaps.iter().map(|p| p.bytes_written).max().unwrap();
    assert!(
        last_written > 0 && last_written <= std::fs::metadata(&output).unwrap().len(),
        "最大 bytes_written={last_written} 应在 (0, 最终大小] 内"
    );
}

// ---------- 本地代码页（GBK）条目名兼容 ----------

/// 用等长的 ASCII 占位名生成不带 UTF-8 标志的 ZIP，再替换本地头和中央目录中的文件名。
fn craft_legacy_zip(path: &Path, legacy: &[u8], content: &[u8]) {
    let placeholder = "x".repeat(legacy.len());
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file(&placeholder, SimpleFileOptions::default())
        .unwrap();
    writer.write_all(content).unwrap();
    let mut data = writer.finish().unwrap().into_inner();
    let offsets = data
        .windows(legacy.len())
        .enumerate()
        .filter_map(|(pos, w)| (w == placeholder.as_bytes()).then_some(pos))
        .collect::<Vec<_>>();
    assert_eq!(offsets.len(), 2);
    for offset in offsets {
        data[offset..offset + legacy.len()].copy_from_slice(legacy);
    }
    fs::write(path, data).unwrap();
}

#[test]
fn gbk_named_archive_lists_and_extracts_chinese() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("gbk.zip");
    craft_legacy_zip(
        &archive,
        &encoding_rs::GBK.encode("中文条目.txt").0,
        b"GBK payload",
    );
    let entries = backend().list(&archive).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "中文条目.txt", "GBK 名应解码为中文");

    let out = tmp.path().join("out");
    backend()
        .extract(
            &archive,
            &out,
            &ExtractOptions::default(),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(out.join("中文条目.txt")).unwrap(),
        "GBK payload"
    );
}

/// 暂停语义端到端：预置暂停的上下文在 create 的检查点等待，
/// 后台解除后任务继续并成功完成（等待期取消不触发）。
#[test]
fn create_waits_while_paused_and_completes_after_resume() {
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    for i in 0..5 {
        write_file(&src.join(format!("f{i}.bin")), &vec![7u8; 64 * 1024]);
    }
    let output = tmp.path().join("paused.zip");

    let pause = PauseToken::new();
    pause.pause();
    let ctx = TaskContext::with(
        Arc::new(|_: &Progress| {}) as ProgressSink,
        CancelToken::new(),
    )
    .with_pause_token(pause.clone());
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        pause.resume();
    });

    let started = Instant::now();
    backend()
        .create(
            &output,
            &[src],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &ctx,
        )
        .unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "暂停期间 create 应在检查点等待（实际 {:?}）",
        started.elapsed()
    );
    assert!(output.exists(), "解除暂停后应完成压缩包");
    releaser.join().unwrap();
}

#[test]
fn legacy_names_roundtrip_from_raw_bytes_in_selection() {
    use mzip_format_zip::NameEncoding;
    let tmp = tempfile::tempdir().unwrap();
    for (i, (name, encoding, mode)) in [
        ("中文.txt", encoding_rs::GB18030, NameEncoding::Gbk),
        ("テスト.txt", encoding_rs::SHIFT_JIS, NameEncoding::ShiftJis),
    ]
    .into_iter()
    .enumerate()
    {
        let legacy = encoding.encode(name).0;
        let zip = tmp.path().join("old.zip");
        craft_legacy_zip(&zip, &legacy, b"payload");
        assert_eq!(backend().list(&zip).unwrap()[0].name, name);
        assert_ne!(
            backend().list_encoded(&zip, NameEncoding::Cp437).unwrap()[0].name,
            name
        );
        let entry = backend().list_encoded(&zip, mode).unwrap().remove(0);
        let out = tmp.path().join(i.to_string());
        let opts = ExtractOptions {
            entries: Some(vec![entry.name]),
            ..ExtractOptions::default()
        };
        let result = backend()
            .extract_encoded(&zip, &out, &opts, &TaskContext::new(), mode)
            .unwrap();
        assert_eq!(result.files_written, 1);
        assert_eq!(fs::read(out.join(name)).unwrap(), b"payload");
    }
}

#[test]
fn password_prompt_precedes_plain_output_in_mixed_zip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mixed.zip");
    let out = tmp.path().join("out");
    let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    writer
        .start_file("plain.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"public").unwrap();
    writer
        .start_file(
            "private.txt",
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "pw"),
        )
        .unwrap();
    writer.write_all(b"private").unwrap();
    writer.finish().unwrap();
    let ctx = TaskContext::new();
    assert!(matches!(
        backend().extract(&path, &out, &ExtractOptions::default(), &ctx),
        Err(MzipError::PasswordRequired { .. })
    ));
    assert!(!out.exists());
    let plain = ExtractOptions {
        entries: Some(vec!["plain.txt".into()]),
        ..ExtractOptions::default()
    };
    backend().extract(&path, &out, &plain, &ctx).unwrap();
    assert_eq!(fs::read(out.join("plain.txt")).unwrap(), b"public");
}

#[test]
fn transfer_copy_is_source_to_destination_and_retains_comment() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.zip");
    let dest = tmp.path().join("destination.zip");
    tree_archive(&src);
    let before = read_file(&src);
    let mut writer = zip::ZipWriter::new(fs::File::create(&dest).unwrap());
    writer.set_comment("note").unwrap();
    writer.finish().unwrap();
    let ctx = TaskContext::new();
    backend()
        .copy_entries(
            &src,
            &dest,
            &["d".into(), "d/b.txt".into()],
            None,
            None,
            &ctx,
        )
        .unwrap();
    assert_eq!(read_file(&src), before);
    let archive = zip::ZipArchive::new(fs::File::open(&dest).unwrap()).unwrap();
    assert_eq!(archive.comment(), b"note");
    assert!(archive.file_names().any(|s| s == "d/b.txt"));
    assert!(archive.file_names().any(|s| s == "d/c/c.txt"));
    assert!(!archive.file_names().any(|s| s == "a.txt"));
}

#[test]
fn transfer_move_failure_leaves_both_zip_files_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.zip");
    let dest = tmp.path().join("destination.zip");
    tree_archive(&src);
    craft_archive(&dest, &[("d", b"file")]);
    let before = (read_file(&src), read_file(&dest));
    let ctx = TaskContext::new();
    for names in [
        vec!["d/b.txt".into()],
        vec!["a.txt".into(), "missing".into()],
        vec!["a.txt".into(), String::new()],
    ] {
        assert!(
            backend()
                .move_entries(&src, &dest, &names, None, None, &ctx)
                .is_err()
        );
        assert_eq!((read_file(&src), read_file(&dest)), before);
    }
    assert!(
        backend()
            .move_entries(&src, &src, &[], None, None, &ctx)
            .is_err()
    );
    assert!(
        backend()
            .rename_entry(&src, "a.txt", "d", None, &ctx)
            .is_err()
    );
    assert_eq!(read_file(&src), before.0);
}

#[test]
fn transfer_cancel_during_source_rewrite_does_not_publish_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.zip");
    let dest = tmp.path().join("destination.zip");
    tree_archive(&src);
    craft_archive(&dest, &[("seed", b"file")]);
    let before = (read_file(&src), read_file(&dest));
    let token = CancelToken::new();
    let cancel = token.clone();
    let ctx = TaskContext::with(
        Arc::new(move |p| {
            if p.current.as_deref() == Some("a.txt") {
                cancel.cancel();
            }
        }),
        token,
    );
    let result = backend().move_entries(&src, &dest, &["d".into()], None, None, &ctx);
    assert!(matches!(result, Err(MzipError::Cancelled)));
    assert_eq!((read_file(&src), read_file(&dest)), before);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
}

#[test]
fn transfer_keeps_aes_entries_encrypted_and_readable() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.zip");
    let dest = tmp.path().join("destination.zip");
    let input = tmp.path().join("example");
    fs::write(&input, b"example").unwrap();
    let ctx = TaskContext::new();
    let options = CreateOptions {
        password: Some("test-only".into()),
        ..CreateOptions::default()
    };
    backend().create(&src, &[input], &options, &ctx).unwrap();
    craft_archive(&dest, &[("seed", b"file")]);
    backend()
        .move_entries(&src, &dest, &["example".into()], None, None, &ctx)
        .unwrap();
    assert!(matches!(
        backend().test(&dest, &ctx),
        Err(MzipError::PasswordRequired { .. })
    ));
    backend()
        .test_with_password(&dest, options.password.as_deref(), &ctx)
        .unwrap();
    assert_eq!(names(&backend(), &src), Vec::<String>::new());
}

#[cfg(windows)]
#[test]
fn transfer_move_rolls_back_when_source_is_locked_by_another_program() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.zip");
    let dest = other.path().join("destination.zip");
    tree_archive(&src);
    craft_archive(&dest, &[("seed", b"file")]);
    let before = (read_file(&src), read_file(&dest));
    let _lock = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&src)
        .unwrap();
    let result =
        backend().move_entries(&src, &dest, &["d".into()], None, None, &TaskContext::new());
    assert!(matches!(result, Err(MzipError::Io { .. })));
    assert_eq!((read_file(&src), read_file(&dest)), before);
    for dir in [tmp, other] {
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
