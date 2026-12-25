use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use libmkiso::{FilenamePolicy, IsoOptions};
use mzip_core::{
    ArchiveBackend, CancelToken, ExtractOptions, MzipError, OverwritePolicy, TaskContext,
};
use mzip_format_readonly::ReadOnlyBackend::{Iso, Rar};

fn image(dir: &Path, udf: bool) -> PathBuf {
    let input = dir.join("src");
    fs::create_dir_all(input.join("文档")).unwrap();
    fs::create_dir_all(input.join("empty")).unwrap();
    fs::write(input.join("文档/示例.txt"), "中文内容").unwrap();
    fs::write(input.join("data.bin"), vec![3; 256 * 1024]).unwrap();
    let path = dir.join("disc.ISO");
    if udf {
        libmkiso::write_udf(&input, &path).unwrap();
    } else {
        libmkiso::write_iso9660_with_options(
            &input,
            &path,
            &IsoOptions {
                joliet: true,
                filename_policy: FilenamePolicy::Mangle,
                ..Default::default()
            },
        )
        .unwrap();
    }
    path
}

#[test]
fn joliet_and_udf_unicode_paths_and_partial_extraction() {
    for udf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = image(dir.path(), udf);
        let entries = Iso.list(&path).unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.name == "文档/示例.txt" && e.size == 12)
        );
        assert!(entries.iter().any(|e| e.name == "empty/" && e.is_dir()));
        let ctx = TaskContext::new();
        Iso.test(&path, &ctx).unwrap();
        let out = dir.path().join("out");
        let options = ExtractOptions {
            entries: Some(vec!["文档".into(), "empty/".into()]),
            ..Default::default()
        };
        let summary = Iso.extract(&path, &out, &options, &ctx).unwrap();
        assert_eq!(summary.files_written, 1);
        assert_eq!(summary.bytes_written, 12);
        assert_eq!(
            fs::read_to_string(out.join("文档/示例.txt")).unwrap(),
            "中文内容"
        );
        assert!(out.join("empty").is_dir());
        assert!(!out.join("data.bin").exists());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn hdiutil_iso_with_and_without_joliet() {
    for joliet in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("src");
        let name = if joliet {
            "文档/说明 文件.txt"
        } else {
            "HELLO.TXT"
        };
        fs::create_dir_all(input.join(name).parent().unwrap()).unwrap();
        fs::write(input.join(name), "中文内容").unwrap();
        let path = dir.path().join("disc.iso");
        let mut command = std::process::Command::new("hdiutil");
        command.args(["makehybrid", "-iso", "-quiet"]);
        if joliet {
            command.arg("-joliet");
        }
        assert!(
            command
                .arg("-o")
                .arg(&path)
                .arg(&input)
                .status()
                .unwrap()
                .success()
        );

        let ctx = TaskContext::new();
        assert!(Iso.list(&path).unwrap().iter().any(|e| e.name == name));
        Iso.test(&path, &ctx).unwrap();
        let out = dir.path().join("out");
        Iso.extract(&path, &out, &ExtractOptions::default(), &ctx)
            .unwrap();
        assert_eq!(fs::read(out.join(name)).unwrap(), "中文内容".as_bytes());

        // 即使是 Apple 镜像，也不能把缺失的数据区当成可用镜像。
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(18 * 2048)
            .unwrap();
        assert!(Iso.test(&path, &ctx).is_err());
    }
}

#[test]
fn cancel_and_limits_keep_old_file_without_temporary_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let path = image(dir.path(), false);
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let original = out.join("data.bin");
    fs::write(&original, b"old").unwrap();
    let mut opts = ExtractOptions {
        entries: Some(vec!["data.bin".into()]),
        overwrite: OverwritePolicy::Overwrite,
        ..Default::default()
    };
    let token = CancelToken::new();
    let cancel = token.clone();
    let ctx = TaskContext::with(
        Arc::new(move |p| {
            if p.bytes_done > 0 {
                cancel.cancel();
            }
        }),
        token,
    );
    assert!(matches!(
        Iso.extract(&path, &out, &opts, &ctx),
        Err(MzipError::Cancelled)
    ));
    opts.limits.max_total_output = Some(42);
    assert!(matches!(
        Iso.extract(&path, &out, &opts, &TaskContext::new()),
        Err(MzipError::LimitExceeded { .. })
    ));
    assert_eq!(fs::read(&original).unwrap(), b"old");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
}

#[test]
fn broken_images_and_wrong_extensions_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = image(dir.path(), false);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(50_000)
        .unwrap();
    assert!(Iso.test(&path, &TaskContext::new()).is_err());
    assert!(Rar.list(&path).is_err());
}

// 构造单条目 RAR 4 存储包，便于独立测试路径和 CRC 失败。
fn stored(name: &str) -> Vec<u8> {
    fn block(out: &mut Vec<u8>, kind: u8, flags: u16, data: &[u8]) {
        let mut header = vec![kind];
        header.extend(flags.to_le_bytes());
        header.extend(u16::try_from(7 + data.len()).unwrap().to_le_bytes());
        header.extend(data);
        out.extend(&crc32fast::hash(&header).to_le_bytes()[..2]);
        out.extend(header);
    }
    let mut out = b"Rar!\x1a\x07\x00".to_vec();
    block(&mut out, 0x73, 0, &[0; 6]);
    let mut file = vec![3, 0, 0, 0, 3, 0, 0, 0, 2];
    file.extend(crc32fast::hash(b"abc").to_le_bytes());
    file.extend([0, 0, 0, 0, 29, 0x30]);
    file.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
    file.extend([0x20, 0, 0, 0]);
    file.extend(name.as_bytes());
    block(&mut out, 0x74, 0x8000, &file);
    out.extend(b"abc");
    block(&mut out, 0x7b, 0x4000, &[]);
    out
}

#[test]
fn rar_overwrite_conflicts_crc_and_unsafe_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.rar");
    let out = dir.path().join("out");
    let mut rar = stored("a.txt");
    fs::write(&path, &rar).unwrap();
    let ctx = TaskContext::new();
    Rar.test(&path, &ctx).unwrap();
    let mut opts = ExtractOptions::default();
    Rar.extract(&path, &out, &opts, &ctx).unwrap();
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"abc");
    assert!(matches!(
        Rar.extract(&path, &out, &opts, &ctx),
        Err(MzipError::OverwriteUnresolved { .. })
    ));
    opts.overwrite = OverwritePolicy::Skip;
    assert_eq!(
        Rar.extract(&path, &out, &opts, &ctx).unwrap().skipped.len(),
        1
    );
    opts.overwrite = OverwritePolicy::AutoRename;
    Rar.extract(&path, &out, &opts, &ctx).unwrap();
    assert!(out.join("a (2).txt").is_file());
    opts.overwrite = OverwritePolicy::Overwrite;
    let pos = rar.len() - 10;
    rar[pos] ^= 1;
    fs::write(&path, rar).unwrap();
    assert!(Rar.extract(&path, &out, &opts, &ctx).is_err());
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"abc");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    let original = stored("input.rar");
    fs::write(&path, &original).unwrap();
    assert_eq!(
        Rar.extract(&path, dir.path(), &opts, &ctx)
            .unwrap()
            .skipped
            .len(),
        1
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::write(&path, stored("../outside.txt")).unwrap();
    assert_eq!(
        Rar.extract(&path, &out, &opts, &ctx).unwrap().skipped.len(),
        1
    );
    assert!(!dir.path().join("outside.txt").exists());
}

#[test]
fn encrypted_rar_requires_password_and_round_trips() {
    use rar_rs::ArchiveVersion::{V29, V50};
    let ctx = TaskContext::new();
    for (version, headers) in [(V29, false), (V29, true), (V50, false), (V50, true)] {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("protected.rar");
        let options = rar_rs::WriterOptions::new()
            .compression(version)
            .password("pw")
            .encrypt_headers(headers);
        let mut writer = rar_rs::ArchiveWriter::create_with(&archive, options).unwrap();
        writer.add_bytes("test.txt", b"data").unwrap();
        writer.finish().unwrap();
        if headers {
            assert!(matches!(
                Rar.list(&archive),
                Err(MzipError::PasswordRequired { .. })
            ));
        } else {
            assert!(Rar.list(&archive).unwrap()[0].is_encrypted);
        }
        assert!(matches!(
            Rar.test(&archive, &ctx),
            Err(MzipError::PasswordRequired { .. })
        ));
        assert!(matches!(
            Rar.test_with_password(&archive, Some("wrong"), &ctx),
            Err(MzipError::WrongPassword)
        ));
        assert_eq!(
            Rar.list_with_password(&archive, "pw").unwrap()[0].name,
            "test.txt"
        );
        Rar.test_with_password(&archive, Some("pw"), &ctx).unwrap();
        Rar.extract(
            &archive,
            root.path(),
            &ExtractOptions {
                password: Some("pw".into()),
                ..Default::default()
            },
            &ctx,
        )
        .unwrap();
        assert_eq!(fs::read(root.path().join("test.txt")).unwrap(), b"data");
    }
}
