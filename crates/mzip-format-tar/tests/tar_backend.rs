//! mzip-format-tar 集成测试：
//! TAR 与组合流（tar.gz/tgz/tar.bz2/tbz2/tar.xz/txz/tar.zst/tar.zstd/tzst/tar.lz4）往返（中文/空目录/
//! 嵌套/mtime）、GZ/BZ2/XZ/Zstandard/LZ4 单流往返与手工构造 gzip 兼容性、条目选择、
//! 覆盖策略、取消、路径穿越拦截、密码拒绝、损坏检测与输出上限。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use mzip_core::MzipError;
use mzip_core::backend::ArchiveBackend;
use mzip_core::options::{
    CompressionLevel, CreateOptions, ExtractOptions, OverwritePolicy, SafetyLimits,
};
use mzip_core::progress::{CancelToken, TaskContext};
use mzip_format_tar::{Bz2Backend, GzBackend, Lz4Backend, TarBackend, XzBackend, ZstdBackend};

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

/// 512 字节的重复二进制样本（repeat 语法不支持多元素，改用迭代器）。
fn bin_payload() -> Vec<u8> {
    (0..512)
        .map(|i| [0u8, 1, 2, 0xAB, 0xCD, 0xEF][i % 6])
        .collect()
}

/// 构造样本目录：README、中文子目录、空目录、深层嵌套与二进制内容。
fn make_sample_dir(dir: &Path) -> PathBuf {
    let root = dir.join("样本");
    write_file(&root.join("README.md"), b"hello mzip\n");
    write_file(
        &root.join("中文目录").join("文档.txt"),
        "中文内容 Hello 世界".as_bytes(),
    );
    fs::create_dir_all(root.join("中文目录").join("空目录")).unwrap();
    write_file(
        &root.join("nested").join("deep").join("file.bin"),
        &bin_payload(),
    );
    root
}

fn sample_names(root: &str) -> Vec<String> {
    vec![
        format!("{root}/"),
        format!("{root}/README.md"),
        format!("{root}/中文目录/"),
        format!("{root}/中文目录/文档.txt"),
        format!("{root}/中文目录/空目录/"),
        format!("{root}/nested/"),
        format!("{root}/nested/deep/"),
        format!("{root}/nested/deep/file.bin"),
    ]
}

fn assert_roundtrip(archive: &Path, root_name: &str) {
    let names: Vec<String> = TarBackend
        .list(archive)
        .unwrap()
        .iter()
        .map(|e| e.name.clone())
        .collect();
    let expected = sample_names(root_name);
    for name in &expected {
        assert!(
            names.contains(name),
            "{} 缺少条目 {name}（实际 {names:?}）",
            archive.display()
        );
    }
    // 目录条目保持尾部 `/` 约定
    let dir = TarBackend
        .list(archive)
        .unwrap()
        .into_iter()
        .find(|e| e.name == format!("{root_name}/中文目录/"))
        .unwrap();
    assert!(dir.is_dir());

    let out = archive.with_extension("out");
    let summary = TarBackend
        .extract(
            archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(
        summary.files_written,
        3,
        "{} 应解出 3 个文件",
        archive.display()
    );
    assert!(
        summary.skipped.is_empty(),
        "{} 不应有跳过：{:?}",
        archive.display(),
        summary.skipped
    );
    let root = out.join(root_name);
    assert_eq!(read_file(&root.join("README.md")), b"hello mzip\n");
    assert_eq!(
        read_file(&root.join("中文目录").join("文档.txt")),
        "中文内容 Hello 世界".as_bytes()
    );
    assert_eq!(
        read_file(&root.join("nested").join("deep").join("file.bin")),
        bin_payload()
    );
    // 空目录默认保留
    assert!(root.join("中文目录").join("空目录").is_dir());

    TarBackend.test(archive, &TaskContext::new()).unwrap();
}

/// 目录内（含子目录）是否存在未清理的临时文件。
fn has_tmp_leftover(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains(".mzip-tmp"))
            {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// TAR 家族往返

#[test]
fn tar_plain_roundtrip_keeps_chinese_dirs_and_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let mtime = 1_600_000_000;
    mzip_core::path::restore_modified_time(&root.join("README.md"), Some(mtime)).unwrap();

    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    assert_roundtrip(&archive, "样本");

    // mtime 保留：列举条目的修改时间与源文件一致
    let readme = TarBackend
        .list(&archive)
        .unwrap()
        .into_iter()
        .find(|e| e.name == "样本/README.md")
        .unwrap();
    assert_eq!(readme.modified, Some(mtime));
    let extracted_mtime = fs::metadata(dir.path().join("包.out/样本/README.md"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(extracted_mtime, mtime);

    assert!(!has_tmp_leftover(dir.path()));
}

#[test]
fn tar_combo_streams_roundtrip_all_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    for name in [
        "包.tar.gz",
        "包.TGZ",
        "包.tar.bz2",
        "包.tbz",
        "包.tbz2",
        "包.tar.xz",
        "包.txz",
        "包.tar.zst",
        "包.tar.zstd",
        "包.tzst",
        "包.tar.lz4",
    ] {
        let archive = dir.path().join(name);
        TarBackend
            .create(
                &archive,
                std::slice::from_ref(&root),
                &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
                &TaskContext::new(),
            )
            .unwrap();
        assert!(archive.is_file(), "{name} 未创建");
        assert_roundtrip(&archive, "样本");
    }
    assert!(!has_tmp_leftover(dir.path()));
}

#[test]
fn tar_rename_of_tar_gz_is_still_openable() {
    // 同一字节流换组合扩展名（tar.gz → tgz / txz）仍可打开
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let src = dir.path().join("a.tar.gz");
    TarBackend
        .create(
            &src,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    for name in ["b.tgz", "c.txz"] {
        let renamed = dir.path().join(name);
        fs::copy(&src, &renamed).unwrap();
        // b.tgz 是合法 gzip TAR；c.txz 扩展名与内容不符应报“压缩包无效”
        if name == "b.tgz" {
            assert!(TarBackend.list(&renamed).is_ok());
        } else {
            let err = TarBackend.list(&renamed).unwrap_err();
            assert!(
                matches!(err, MzipError::InvalidArchive { .. }),
                "扩展名与内容不符应报压缩包无效，实际 {err:?}"
            );
        }
    }
}

#[test]
fn tar_rejects_password_and_bad_extension() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let mut opts = create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal);
    opts.password = Some("secret".to_owned());
    let err = TarBackend
        .create(
            &dir.path().join("a.tar"),
            &[root],
            &opts,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::UnsupportedFeature(_)),
        "密码必须报错：{err:?}"
    );

    let err = TarBackend
        .create(
            &dir.path().join("a.rar"),
            &[dir.path().to_path_buf()],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::UnsupportedFormat(_)));
}

#[test]
fn tar_lists_invalid_data_as_invalid_archive() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["坏.tar", "坏.tar.gz", "坏.tgz"] {
        let p = dir.path().join(name);
        fs::write(&p, b"definitely not a tar stream").unwrap();
        let err = TarBackend.list(&p).unwrap_err();
        assert!(
            matches!(err, MzipError::InvalidArchive { .. }),
            "{name} 应报压缩包无效，实际 {err:?}"
        );
    }
}

#[test]
fn tar_truncated_stream_fails_test() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let archive = dir.path().join("包.tar.gz");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    // 截断后 CRC/数据流校验失败
    let full = fs::read(&archive).unwrap();
    fs::write(&archive, &full[..full.len() / 2]).unwrap();
    let err = TarBackend.test(&archive, &TaskContext::new()).unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidArchive { .. }),
        "截断流应校验失败，实际 {err:?}"
    );
}

// ---------------------------------------------------------------------------
// 条目选择 / 覆盖策略 / 空目录清理

#[test]
fn tar_entry_selection_extracts_subtree_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    let out = dir.path().join("sel");
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        entries: Some(vec!["样本/中文目录".to_owned()]),
        ..ExtractOptions::default()
    };
    let summary = TarBackend
        .extract(&archive, &out, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 1);
    assert!(out.join("样本").join("中文目录").join("文档.txt").is_file());
    assert!(!out.join("样本").join("README.md").exists());

    // 空选择集 = 0 条目
    let out2 = dir.path().join("none");
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        entries: Some(vec![]),
        ..ExtractOptions::default()
    };
    let summary = TarBackend
        .extract(&archive, &out2, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 0);
    assert_eq!(summary.dirs_created, 0);
}

#[test]
fn tar_overwrite_policies_skip_ask_rename_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let out = dir.path().join("t");
    TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();

    // Skip：全部跳过
    let summary = TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 0);
    assert_eq!(summary.skipped.len(), 3);

    // Ask：冲突未解析 → OverwriteUnresolved
    let err = TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Ask),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::OverwriteUnresolved { .. }));

    // AutoRename：生成 “文档 (2).txt”
    let summary = TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::AutoRename),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 3);
    assert!(
        out.join("样本")
            .join("中文目录")
            .join("文档 (2).txt")
            .is_file()
    );

    // Overwrite：内容替换
    write_file(&out.join("样本").join("README.md"), b"stale");
    let summary = TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 3);
    assert_eq!(
        read_file(&out.join("样本").join("README.md")),
        b"hello mzip\n"
    );

    assert!(!has_tmp_leftover(dir.path()));
}

#[test]
fn tar_keep_empty_dirs_false_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let out = dir.path().join("t");
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        keep_empty_dirs: false,
        ..ExtractOptions::default()
    };
    TarBackend
        .extract(&archive, &out, &opts, &TaskContext::new())
        .unwrap();
    assert!(!out.join("样本").join("中文目录").join("空目录").exists());
    // 有内容的目录仍在
    assert!(out.join("样本").join("nested").join("deep").is_dir());
}

// ---------------------------------------------------------------------------
// 安全：路径穿越、取消、输出上限

/// 用 tar crate 直接构造带恶意条目名的归档（绕过创建端的同名规划）。
fn craft_tar_with_entry(path: &Path, name: &str, content: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut builder = tar::Builder::new(file);
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    // 直接改写 name 字段绕过 set_path 校验；append 原样写出头部
    let old = header.as_old_mut();
    let name_bytes = name.as_bytes();
    old.name[..name_bytes.len()].copy_from_slice(name_bytes);
    old.name[name_bytes.len()] = 0;
    header.set_cksum();
    builder.append(&header, content).unwrap();
    builder.finish().unwrap();
}

#[test]
fn tar_unsafe_entry_paths_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("evil.tar");
    craft_tar_with_entry(&archive, "../evil.txt", b"boom");
    let out = dir.path().join("t");
    let summary = TarBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 0);
    assert_eq!(summary.skipped.len(), 1);
    assert!(summary.skipped[0].reason.contains("父目录跳转"));
    assert!(!dir.path().join("evil.txt").exists());
}

#[test]
fn tar_pre_cancelled_token_aborts_create_and_extract() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(std::sync::Arc::new(|_| {}), token.clone());

    let err = TarBackend
        .create(
            &dir.path().join("包.tar"),
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &ctx,
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled));
    assert!(!dir.path().join("包.tar").exists());
    assert!(!has_tmp_leftover(dir.path()));

    // 先正常创建，再预取消解压
    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[make_sample_dir(dir.path())],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let err = TarBackend
        .extract(
            &archive,
            dir.path().join("t").as_path(),
            &extract_opts(OverwritePolicy::Overwrite),
            &ctx,
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::Cancelled));
}

#[test]
fn tar_output_caps_abort_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    let archive = dir.path().join("包.tar");
    TarBackend
        .create(
            &archive,
            &[root],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        limits: SafetyLimits {
            max_total_output: Some(64),
            ..SafetyLimits::default()
        },
        ..ExtractOptions::default()
    };
    let err = TarBackend
        .extract(
            &archive,
            dir.path().join("t").as_path(),
            &opts,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::LimitExceeded { .. }),
        "超出输出上限应中止，实际 {err:?}"
    );
    assert!(!has_tmp_leftover(dir.path()));
}

// ---------------------------------------------------------------------------
// GZ / BZ2 / XZ 单流

#[test]
fn gz_single_stream_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("数据.txt");
    write_file(
        &input,
        "gzip 内容，中文与 English 混排".repeat(50).as_bytes(),
    );
    let mtime = 1_600_000_000;
    mzip_core::path::restore_modified_time(&input, Some(mtime)).unwrap();

    let archive = dir.path().join("数据.txt.gz");
    GzBackend
        .create(
            &archive,
            std::slice::from_ref(&input),
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    assert!(archive.is_file());

    // 列举恰好 1 条：stem、ISIZE 提示大小、压缩后大小
    let list = GzBackend.list(&archive).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "数据.txt");
    assert_eq!(
        list[0].size,
        u64::try_from("gzip 内容，中文与 English 混排".repeat(50).len()).unwrap()
    );
    assert_eq!(
        list[0].compressed_size,
        fs::metadata(&archive).unwrap().len()
    );
    assert_eq!(list[0].modified, Some(mtime));

    // 解压产出 target/stem
    let out = dir.path().join("out");
    let summary = GzBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 1);
    assert_eq!(read_file(&out.join("数据.txt")), read_file(&input));
    let extracted_mtime = fs::metadata(out.join("数据.txt"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(extracted_mtime, mtime);

    GzBackend.test(&archive, &TaskContext::new()).unwrap();
    assert!(!has_tmp_leftover(dir.path()));
}

#[test]
fn gz_accepts_hand_crafted_stream_from_flate2() {
    // 兼容性：非 mzip 生成（flate2 直接编码）的 gzip 也能解压
    let dir = tempfile::tempdir().unwrap();
    let content = "外部工具生成的 gzip 内容 中文".as_bytes();
    let archive = dir.path().join("外部.gz");
    let file = fs::File::create(&archive).unwrap();
    let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    enc.write_all(content).unwrap();
    enc.finish().unwrap().sync_all().unwrap();

    let out = dir.path().join("out");
    let summary = GzBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Overwrite),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 1);
    assert_eq!(read_file(&out.join("外部")), content);
    GzBackend.test(&archive, &TaskContext::new()).unwrap();
}

#[test]
fn compressed_single_stream_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("说明.md");
    write_file(
        &input,
        "bzip2 / xz 单流内容，中文测试".repeat(64).as_bytes(),
    );

    for (backend, archive_name) in [
        (&Bz2Backend as &dyn ArchiveBackend, "说明.md.bz2"),
        (&XzBackend as &dyn ArchiveBackend, "说明.md.xz"),
        (&ZstdBackend, "说明.md.zst"),
        (&ZstdBackend, "说明.md.zstd"),
        (&Lz4Backend, "说明.md.lz4"),
    ] {
        let archive = dir.path().join(archive_name);
        backend
            .create(
                &archive,
                std::slice::from_ref(&input),
                &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Maximum),
                &TaskContext::new(),
            )
            .unwrap();

        let list = backend.list(&archive).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "说明.md");

        let out = dir.path().join(format!("{archive_name}-out"));
        let summary = backend
            .extract(
                &archive,
                &out,
                &extract_opts(OverwritePolicy::Overwrite),
                &TaskContext::new(),
            )
            .unwrap();
        assert_eq!(summary.files_written, 1);
        assert_eq!(read_file(&out.join("说明.md")), read_file(&input));
        backend.test(&archive, &TaskContext::new()).unwrap();
    }
    assert!(!has_tmp_leftover(dir.path()));
}

#[test]
fn single_stream_rejects_dir_multi_input_and_password() {
    let dir = tempfile::tempdir().unwrap();
    let root = make_sample_dir(dir.path());
    for backend in [
        &GzBackend as &dyn ArchiveBackend,
        &Bz2Backend,
        &XzBackend,
        &ZstdBackend,
        &Lz4Backend,
    ] {
        let ext = match backend.format() {
            mzip_core::ArchiveFormat::Gz => "gz",
            mzip_core::ArchiveFormat::Bz2 => "bz2",
            _ => "xz",
        };
        // 目录输入
        let err = backend
            .create(
                &dir.path().join(format!("a.{ext}")),
                std::slice::from_ref(&root),
                &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
                &TaskContext::new(),
            )
            .unwrap_err();
        assert!(
            matches!(err, MzipError::UnsupportedFeature(_)),
            "目录输入应报不支持：{err:?}"
        );
        // 多文件输入
        let f1 = dir.path().join("f1.txt");
        let f2 = dir.path().join("f2.txt");
        write_file(&f1, b"1");
        write_file(&f2, b"2");
        let err = backend
            .create(
                &dir.path().join(format!("b.{ext}")),
                &[f1, f2],
                &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
                &TaskContext::new(),
            )
            .unwrap_err();
        assert!(matches!(err, MzipError::UnsupportedFeature(_)));
        // 密码
        let mut opts = create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal);
        opts.password = Some("x".to_owned());
        let err = backend
            .create(
                &dir.path().join(format!("c.{ext}")),
                &[dir.path().join("f1.txt")],
                &opts,
                &TaskContext::new(),
            )
            .unwrap_err();
        assert!(
            matches!(err, MzipError::UnsupportedFeature(_)),
            "密码必须报错：{err:?}"
        );
    }
}

#[test]
fn single_stream_wrong_magic_is_invalid_archive() {
    let dir = tempfile::tempdir().unwrap();
    for (name, backend) in [
        ("a.gz", &GzBackend as &dyn ArchiveBackend),
        ("a.bz2", &Bz2Backend as &dyn ArchiveBackend),
        ("a.xz", &XzBackend as &dyn ArchiveBackend),
        ("a.zst", &ZstdBackend),
        ("a.lz4", &Lz4Backend),
    ] {
        let p = dir.path().join(name);
        fs::write(&p, b"not a compressed stream at all").unwrap();
        let err = backend.list(&p).unwrap_err();
        assert!(
            matches!(err, MzipError::InvalidArchive { .. }),
            "{name} 魔数不符应报压缩包无效，实际 {err:?}"
        );
    }
}

#[test]
fn gz_corrupted_crc_fails() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("数据.bin");
    write_file(&input, &[7u8; 4096]);
    let archive = dir.path().join("数据.bin.gz");
    GzBackend
        .create(
            &archive,
            &[input],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    // 篡改正文最后一段（破坏 CRC/数据）
    let mut bytes = fs::read(&archive).unwrap();
    let n = bytes.len();
    bytes[n - 6] ^= 0xFF;
    fs::write(&archive, &bytes).unwrap();
    let err = GzBackend.test(&archive, &TaskContext::new()).unwrap_err();
    assert!(
        matches!(err, MzipError::InvalidArchive { .. }),
        "CRC 校验失败应报压缩包无效，实际 {err:?}"
    );
}

#[test]
fn gz_extract_selection_and_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("文件.txt");
    write_file(&input, b"payload");
    let archive = dir.path().join("文件.txt.gz");
    GzBackend
        .create(
            &archive,
            &[input],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();

    let out = dir.path().join("t");
    // 条目选择：未命中（选择集为空）→ 0 个文件
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        entries: Some(vec![]),
        ..ExtractOptions::default()
    };
    let summary = GzBackend
        .extract(&archive, &out, &opts, &TaskContext::new())
        .unwrap();
    assert_eq!(summary.files_written, 0);

    // Skip：预放同名文件
    write_file(&out.join("文件.txt"), b"old");
    let summary = GzBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Skip),
            &TaskContext::new(),
        )
        .unwrap();
    assert_eq!(summary.files_written, 0);
    assert_eq!(read_file(&out.join("文件.txt")), b"old");

    // Ask → OverwriteUnresolved
    let err = GzBackend
        .extract(
            &archive,
            &out,
            &extract_opts(OverwritePolicy::Ask),
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(matches!(err, MzipError::OverwriteUnresolved { .. }));
}

#[test]
fn single_stream_cancel_and_caps() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("大.txt");
    write_file(&input, &vec![0x5Au8; 64 * 1024]);

    // 预取消
    let token = CancelToken::new();
    token.cancel();
    let ctx = TaskContext::with(std::sync::Arc::new(|_| {}), token);
    for (name, backend) in [
        ("a.gz", &GzBackend as &dyn ArchiveBackend),
        ("a.bz2", &Bz2Backend as &dyn ArchiveBackend),
        ("a.xz", &XzBackend as &dyn ArchiveBackend),
        ("a.zst", &ZstdBackend),
        ("a.lz4", &Lz4Backend),
    ] {
        let err = backend
            .create(
                &dir.path().join(name),
                std::slice::from_ref(&input),
                &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
                &ctx,
            )
            .unwrap_err();
        assert!(
            matches!(err, MzipError::Cancelled),
            "{name} 创建应取消：{err:?}"
        );
    }
    assert!(!has_tmp_leftover(dir.path()));

    // 输出上限（xz 单流：实际输出硬限制）
    let archive = dir.path().join("cap.xz");
    XzBackend
        .create(
            &archive,
            &[input],
            &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Normal),
            &TaskContext::new(),
        )
        .unwrap();
    let opts = ExtractOptions {
        overwrite: OverwritePolicy::Overwrite,
        limits: SafetyLimits {
            max_entry_output: Some(1024),
            ..SafetyLimits::default()
        },
        ..ExtractOptions::default()
    };
    let err = XzBackend
        .extract(
            &archive,
            dir.path().join("t").as_path(),
            &opts,
            &TaskContext::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, MzipError::LimitExceeded { .. }),
        "单流输出超限应中止，实际 {err:?}"
    );
}

#[test]
fn compressed_tar_footer_and_limits_are_checked_before_replacing_files() {
    for suffix in ["xz", "zst", "lz4"] {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("data");
        fs::write(&source, b"after").unwrap();
        let archive = tmp.path().join(format!("test.tar.{suffix}"));
        let ctx = TaskContext::new();
        TarBackend
            .create(
                &archive,
                std::slice::from_ref(&source),
                &CreateOptions::default(),
                &ctx,
            )
            .unwrap();
        fs::write(&source, b"before").unwrap();
        let mut options = extract_opts(OverwritePolicy::Overwrite);
        options.limits.max_total_output = Some(1024);
        assert!(matches!(
            TarBackend.extract(&archive, tmp.path(), &options, &ctx),
            Err(MzipError::LimitExceeded { .. })
        ));
        options.limits.max_total_output = None;
        let mut data = fs::read(&archive).unwrap();
        *data.last_mut().unwrap() ^= 1;
        fs::write(&archive, data).unwrap();
        assert!(TarBackend.list(&archive).is_err());
        assert!(TarBackend.test(&archive, &ctx).is_err());
        assert!(
            TarBackend
                .extract(&archive, tmp.path(), &options, &ctx)
                .is_err()
        );
        assert_eq!(fs::read(&source).unwrap(), b"before");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }
}

#[test]
fn concatenated_frames_and_corrupt_streams() {
    for (ext, backend) in [
        ("zst", &ZstdBackend as &dyn ArchiveBackend),
        ("lz4", &Lz4Backend),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(format!("data.{ext}"));
        let file = tmp.path().join("data");
        let ctx = TaskContext::new();
        let mut bytes = Vec::new();
        let mut expected = Vec::new();
        for part in [vec![42u8; 700_000], Vec::new(), vec![7u8; 70_000]] {
            fs::write(&file, &part).unwrap();
            backend
                .create(
                    &path,
                    std::slice::from_ref(&file),
                    &create_opts(OverwritePolicy::Overwrite, CompressionLevel::Fast),
                    &ctx,
                )
                .unwrap();
            bytes.extend(fs::read(&path).unwrap());
            expected.extend(part);
        }
        fs::write(&path, &bytes).unwrap();
        backend.test(&path, &ctx).unwrap();
        let mut options = extract_opts(OverwritePolicy::Overwrite);
        backend.extract(&path, tmp.path(), &options, &ctx).unwrap();
        assert_eq!(fs::read(&file).unwrap(), expected);
        fs::write(&file, b"before").unwrap();
        options.limits.max_total_output = Some(710_000);
        assert!(matches!(
            backend.extract(&path, tmp.path(), &options, &ctx),
            Err(MzipError::LimitExceeded { .. })
        ));
        options.limits.max_total_output = None;
        for missing in [1, 4, 6, 8] {
            fs::write(&path, &bytes[..bytes.len() - missing]).unwrap();
            assert!(
                backend.test(&path, &ctx).is_err(),
                "{ext} missing {missing}"
            );
            assert!(backend.extract(&path, tmp.path(), &options, &ctx).is_err());
        }
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(backend.test(&path, &ctx).is_err());
        assert!(backend.extract(&path, tmp.path(), &options, &ctx).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"before");
        assert!(!has_tmp_leftover(tmp.path()));
    }
}

#[test]
fn pax_metadata_is_not_a_file_but_its_name_is_legal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.tar");
    let mut tar = tar::Builder::new(fs::File::create(&path).unwrap());
    for (kind, data) in [(b'g', "14 comment=hi\n"), (b'0', "real")] {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::new(kind));
        hdr.set_size(data.len() as u64);
        hdr.set_mode(0o644);
        tar.append_data(&mut hdr, "pax_global_header", data.as_bytes())
            .unwrap();
    }
    drop(tar.into_inner().unwrap());
    let entries = TarBackend.list(&path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].size, 4);
    let out = dir.path().join("out");
    let ctx = TaskContext::new();
    TarBackend.test(&path, &ctx).unwrap();
    let report = TarBackend
        .extract(&path, &out, &ExtractOptions::default(), &ctx)
        .unwrap();
    assert_eq!(report.skipped.len(), 0);
    assert_eq!(fs::read(out.join("pax_global_header")).unwrap(), b"real");
}
