use std::{fs, process::Command};

use mzip_core::{ArchiveBackend, CreateOptions, TaskContext};

#[test]
fn cli_tests_and_extracts_real_first_zip_volume() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("中文 文件.txt");
    let payload = "中文测试和空格路径\n".repeat(800);
    fs::write(&input, payload.as_bytes()).unwrap();
    let base = dir.path().join("sample.zip");
    mzip_format_zip::ZipBackend
        .create(
            &base,
            &[input],
            &CreateOptions {
                volume: Some(1024),
                level: mzip_core::CompressionLevel::Store,
                ..CreateOptions::default()
            },
            &TaskContext::new(),
        )
        .unwrap();
    let first = dir.path().join("sample.zip.001");
    assert!(!base.exists());
    let tested = Command::new(env!("CARGO_BIN_EXE_mzip"))
        .arg("test")
        .arg(&first)
        .output()
        .unwrap();
    assert!(
        tested.status.success(),
        "{}",
        String::from_utf8_lossy(&tested.stderr)
    );
    let out = dir.path().join("out");
    let extracted = Command::new(env!("CARGO_BIN_EXE_mzip"))
        .arg("extract")
        .arg(&first)
        .arg("--dest")
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        extracted.status.success(),
        "{}",
        String::from_utf8_lossy(&extracted.stderr)
    );
    assert_eq!(
        fs::read(out.join("中文 文件.txt")).unwrap(),
        payload.as_bytes()
    );
}

#[test]
fn existing_volumes_obey_ask_and_auto_rename_policies() {
    for (ext, backend) in [
        ("zip", &mzip_format_zip::ZipBackend as &dyn ArchiveBackend),
        ("7z", &mzip_format_7z::SevenZBackend),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.txt");
        fs::write(&input, b"original").unwrap();
        let base = dir.path().join(format!("sample.{ext}"));
        let opts = CreateOptions {
            volume: Some(1024),
            ..CreateOptions::default()
        };
        backend
            .create(
                &base,
                std::slice::from_ref(&input),
                &opts,
                &TaskContext::new(),
            )
            .unwrap();
        let first = dir.path().join(format!("sample.{ext}.001"));
        let original = fs::read(&first).unwrap();
        assert!(
            backend
                .create(
                    &base,
                    std::slice::from_ref(&input),
                    &opts,
                    &TaskContext::new()
                )
                .is_err()
        );
        assert_eq!(fs::read(&first).unwrap(), original);
        let renamed = CreateOptions {
            overwrite: mzip_core::OverwritePolicy::AutoRename,
            ..opts
        };
        backend
            .create(
                &base,
                std::slice::from_ref(&input),
                &renamed,
                &TaskContext::new(),
            )
            .unwrap();
        assert_eq!(fs::read(&first).unwrap(), original);
        let second = dir.path().join(format!("sample (2).{ext}.001"));
        backend.test(&second, &TaskContext::new()).unwrap();
    }
}
