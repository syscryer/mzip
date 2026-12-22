use super::*;

const TYPES: &str = include_str!("mime-types.txt");

pub(super) fn launcher() -> Result<PathBuf> {
    Ok(menu_root()?.join("applications/mzip.desktop"))
}
pub(super) fn installed() -> bool {
    Path::new("/usr/share/applications/mzip.desktop").is_file()
}

// Desktop Entry strings and Exec arguments have separate escaping rules.
fn desktop_exec(exe: &Path) -> String {
    let mut value = String::from("\"");
    for ch in exe.to_string_lossy().chars() {
        match ch {
            '%' => value.push_str("%%"),
            '\\' => value.push_str(r"\\\\"),
            '"' | '$' | '\x60' => {
                value.push_str(r"\\");
                value.push(ch);
            }
            _ => value.push(ch),
        }
    }
    value.push('"');
    value
}

fn types(exts: &[String]) -> String {
    let mut result = String::new();
    for line in TYPES.lines() {
        let mut fields = line.split_whitespace();
        if let Some(ext) = fields.next()
            && exts.iter().any(|s| s == ext)
        {
            for mime in fields {
                result.push_str(mime);
                result.push(';');
            }
        }
    }
    result
}

pub(super) fn registered(path: &Path, system: bool) -> Result<Vec<String>> {
    let entry = Entry {
        path: path.to_owned(),
        text: String::new(),
        executable: false,
    };
    if !entry.owned()? {
        return Ok(if system {
            default_archive_extensions()
        } else {
            vec![]
        });
    }
    let text = fs::read_to_string(path)?;
    Ok(text
        .lines()
        .find_map(|line| line.strip_prefix("X-mzip-Extensions="))
        .unwrap_or("")
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_owned)
        .collect())
}

pub(super) fn associate(
    path: &Path,
    system: bool,
    exe: &Path,
    exts: &[String],
    add: bool,
    dry: bool,
) -> Result<ChangePlan> {
    if exts.is_empty() {
        return Err(PlatformError::invalid_input("请选择文件类型"));
    }
    let mut enabled = registered(path, system)?;
    for ext in exts {
        if add && !enabled.contains(ext) {
            enabled.push(ext.clone())
        }
        if !add {
            enabled.retain(|e| e != ext)
        }
    }
    let mut plan = ChangePlan::new("更新当前用户的打开方式");
    let reset = system && enabled.len() == default_archive_extensions().len()
        || !system && enabled.is_empty();
    let icon = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("share/icons/hicolor/256x256/apps/mzip.png"))
        .filter(|p| p.is_file())
        .map_or_else(
            || "mzip".to_owned(),
            |p| p.to_string_lossy().replace('\\', r"\\"),
        );
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=mzip\nExec={} %f\nIcon={icon}\nTerminal=false\nCategories=Utility;Archiving;\nMimeType={}\nX-mzip-Extensions={}\nX-mzip-Owner={MARKER}\n",
        desktop_exec(exe),
        types(&enabled),
        enabled.join(";")
    );
    Entry {
        path: path.to_owned(),
        text,
        executable: false,
    }
    .apply(!reset, dry, &mut plan)?;
    if !dry
        && let Some(dir) = path.parent()
        && dir.is_dir()
    {
        let tool = "/usr/bin/update-desktop-database";
        if Path::new(tool).is_file()
            && !std::process::Command::new(tool)
                .arg(dir)
                .status()
                .is_ok_and(|s| s.success())
        {
            plan.note("桌面 MIME 缓存刷新失败，请重新登录后检查打开方式");
        }
    }
    Ok(plan)
}

pub(super) fn entries(root: &Path, exe: &Path, action: ShellAction) -> Vec<Entry> {
    let label = title(action);
    let key = action.key();
    let script = format!(
        "#!/bin/sh\n# {MARKER}\nexec {} --shell {key} \"$@\"\n",
        shell_quote(exe)
    );
    let mut entries: Vec<_> = ["nautilus/scripts", "nemo/scripts"]
        .iter()
        .map(|dir| Entry {
            path: root.join(dir).join(&label),
            text: script.clone(),
            executable: true,
        })
        .collect();
    let mime = match action {
        ShellAction::CompressWithDialog
        | ShellAction::CompressToZip
        | ShellAction::CompressToSevenZ => "all/all;".into(),
        ShellAction::Checksum => "all/allfiles;".into(),
        _ => types(&default_archive_extensions()),
    };
    let files = if matches!(action, ShellAction::Checksum | ShellAction::OpenArchive) {
        "%f"
    } else {
        "%F"
    };
    let text = format!(
        "[Desktop Entry]\nType=Service\nMimeType={mime}\nActions=run;\nX-KDE-Submenu=mzip\nX-mzip-Owner={MARKER}\n\n[Desktop Action run]\nName={label}\nIcon=mzip\nExec={} --shell {key} {files}\n",
        desktop_exec(exe)
    );
    entries.push(Entry {
        path: root.join(format!("kio/servicemenus/{key}.desktop")),
        text,
        executable: true,
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mime_round_trip_preserves_other_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("applications/mzip.desktop");
        let bin = Path::new("/opt/Archive Manager/mzip-ui");
        let ext = ["zip".into(), "rar".into()];
        associate(&p, false, bin, &ext, true, true).unwrap();
        assert!(!p.exists());
        associate(&p, false, bin, &ext, true, false).unwrap();
        assert_eq!(registered(&p, false).unwrap(), ext);
        assert!(
            fs::read_to_string(&p)
                .unwrap()
                .contains("application/vnd.rar;")
        );
        associate(&p, false, bin, &ext[..1], false, false).unwrap();
        assert_eq!(registered(&p, false).unwrap(), ["rar"]);
        associate(&p, false, bin, &ext, false, false).unwrap();
        assert!(!p.exists());
        assert!(!tmp.path().join("mimeapps.list").exists());
        for ext in default_archive_extensions() {
            assert!(!types(&[ext]).is_empty());
        }
    }
    #[test]
    fn menu_dry_run_and_foreign_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = Path::new("/opt/My 'App' 100%/mzip-ui");
        let a = ShellAction::ExtractHere;
        let opts = ContextMenuOptions {
            actions: vec![a],
            ..Default::default()
        };
        update_menu(root, exe, &opts, true).unwrap();
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        update_menu(root, exe, &opts, false).unwrap();
        let entries = menu_entries(root, exe, a);
        for e in &entries {
            assert!(e.owned().unwrap())
        }
        let f = &entries[0].path;
        fs::write(f, format!("unrelated {MARKER}")).unwrap();
        assert!(update_menu(root, exe, &opts, false).is_err());
        assert_eq!(
            fs::read_to_string(f).unwrap(),
            format!("unrelated {MARKER}")
        );
    }
}
