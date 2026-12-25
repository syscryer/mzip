#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};

use mzip_core::{ArchiveBackend, CancelToken, CreateOptions, OverwritePolicy, TaskContext};

#[test]
fn failed_archive_replacement_keeps_existing_bytes_for_every_backend() {
    for (ext, backend) in [
        ("zip", &mzip_format_zip::ZipBackend as &dyn ArchiveBackend),
        ("7z", &mzip_format_7z::SevenZBackend),
        ("tar", &mzip_format_tar::TarBackend),
        ("gz", &mzip_format_tar::GzBackend),
        ("bz2", &mzip_format_tar::Bz2Backend),
        ("xz", &mzip_format_tar::XzBackend),
        ("zst", &mzip_format_tar::ZstdBackend),
        ("lz4", &mzip_format_tar::Lz4Backend),
        ("tar.zst", &mzip_format_tar::TarBackend),
        ("tar.lz4", &mzip_format_tar::TarBackend),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.txt");
        let archive = dir.path().join(format!("existing.{ext}"));
        fs::write(&input, b"original data").unwrap();
        backend
            .create(
                &archive,
                std::slice::from_ref(&input),
                &CreateOptions::default(),
                &TaskContext::new(),
            )
            .unwrap();
        let original = fs::read(&archive).unwrap();
        fs::write(&input, b"replacement data").unwrap();
        let guard = Arc::new(Mutex::new(None::<File>));
        let sink_guard = guard.clone();
        let parent = dir.path().to_path_buf();
        let ctx = TaskContext::with(
            Arc::new(move |_| {
                let mut lock = sink_guard.lock().unwrap();
                if lock.is_some() {
                    return;
                }
                for entry in fs::read_dir(&parent).unwrap().flatten() {
                    if entry.file_name().to_string_lossy().contains("mzip-tmp") {
                        // Allow reads/writes but deny DELETE sharing, so publication fails.
                        *lock = Some(
                            OpenOptions::new()
                                .read(true)
                                .share_mode(3)
                                .open(entry.path())
                                .unwrap(),
                        );
                        break;
                    }
                }
            }),
            CancelToken::new(),
        );
        let result = backend.create(
            &archive,
            &[input],
            &CreateOptions {
                overwrite: OverwritePolicy::Overwrite,
                ..CreateOptions::default()
            },
            &ctx,
        );
        assert!(guard.lock().unwrap().is_some(), "{ext}: lock not acquired");
        assert!(result.is_err(), "{ext}: replacement must fail");
        assert_eq!(
            fs::read(&archive).unwrap(),
            original,
            "{ext}: old archive changed"
        );
        backend.test(&archive, &TaskContext::new()).unwrap();
        drop(ctx);
        drop(guard);
    }
}

#[test]
fn locked_old_volume_preserves_complete_original_set() {
    for (ext, backend) in [
        ("zip", &mzip_format_zip::ZipBackend as &dyn ArchiveBackend),
        ("7z", &mzip_format_7z::SevenZBackend),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.bin");
        let mut random = 42u32;
        let bytes: Vec<u8> = (0..64000)
            .map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                u8::try_from(random >> 24).unwrap()
            })
            .collect();
        fs::write(&input, &bytes).unwrap();
        let base = dir.path().join(format!("archive.{ext}"));
        let options = CreateOptions {
            volume: Some(4096),
            overwrite: OverwritePolicy::Overwrite,
            ..CreateOptions::default()
        };
        backend
            .create(
                &base,
                std::slice::from_ref(&input),
                &options,
                &TaskContext::new(),
            )
            .unwrap();
        let volumes: Vec<_> = (1..=1000)
            .map(|n| dir.path().join(format!("archive.{ext}.{n:03}")))
            .take_while(|p| p.is_file())
            .collect();
        assert!(volumes.len() > 2);
        let original: Vec<_> = volumes.iter().map(|p| fs::read(p).unwrap()).collect();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&volumes[1])
            .unwrap();
        fs::write(&input, b"new small archive").unwrap();
        let result = backend.create(&base, &[input], &options, &TaskContext::new());
        assert!(result.is_err(), "{ext}: locked old volume must fail");
        for (path, bytes) in volumes.iter().zip(original) {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        drop(locked);
        backend.test(&volumes[0], &TaskContext::new()).unwrap();
    }
}
