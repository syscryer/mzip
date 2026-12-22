//! Finder Quick Actions installed in the current user's Library/Services.
use super::*;

pub(super) fn entries(root: &Path, exe: &Path, action: ShellAction) -> Vec<Entry> {
    let name = title(action);
    let dir = root.join(format!("{name}.workflow/Contents"));
    let key = action.key();
    let script = if let Some(bundle) = exe
        .ancestors()
        .nth(3)
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
    {
        format!(
            "exec /usr/bin/open -n {} --args --shell {key} \"$@\"",
            shell_quote(bundle)
        )
    } else {
        format!("exec {} --shell {key} \"$@\"", shell_quote(exe))
    };
    let command = script
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER} -->
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{MARKER}.{key}</string>
<key>NSServices</key><array><dict>
<key>NSMenuItem</key><dict><key>default</key><string>{name}</string></dict>
<key>NSMessage</key><string>runWorkflowAsService</string>
<key>NSPortName</key><string>AutomatorRunner</string>
<key>NSRequiredContext</key><dict><key>NSApplicationIdentifier</key><string>com.apple.finder</string></dict>
<key>NSSendFileTypes</key><array><string>public.item</string></array>
</dict></array></dict></plist>"#
    );
    let workflow = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER} -->
<plist version="1.0"><dict>
<key>AMApplicationBuild</key><string>523</string>
<key>AMApplicationVersion</key><string>2.10</string>
<key>AMDocumentVersion</key><string>2</string>
<key>actions</key><array><dict><key>action</key><dict>
<key>AMActionVersion</key><string>2.0.3</string>
<key>AMAccepts</key><dict><key>Container</key><string>List</string><key>Optional</key><true/><key>Types</key><array><string>com.apple.cocoa.string</string></array></dict>
<key>AMProvides</key><dict><key>Container</key><string>List</string><key>Types</key><array><string>com.apple.cocoa.string</string></array></dict>
<key>AMParameterProperties</key><dict/>
<key>AMActionParameters</key><dict>
<key>COMMAND_STRING</key><string>{command}</string>
<key>inputMethod</key><integer>1</integer>
<key>shell</key><string>/bin/sh</string>
<key>source</key><string></string></dict>
<key>ActionBundlePath</key><string>/System/Library/Automator/Run Shell Script.action</string>
<key>ActionName</key><string>Run Shell Script</string>
<key>BundleIdentifier</key><string>com.apple.RunShellScript</string>
<key>Class Name</key><string>RunShellScriptAction</string>
<key>isViewVisible</key><true/>
</dict></dict></array>
<key>connectors</key><dict/>
<key>workflowMetaData</key><dict>
<key>workflowTypeIdentifier</key><string>com.apple.Automator.servicesMenu</string>
<key>serviceApplicationBundleID</key><string>com.apple.finder</string>
<key>serviceApplicationPath</key><string>/System/Library/CoreServices/Finder.app</string>
<key>serviceInputTypeIdentifier</key><string>com.apple.Automator.fileSystemObject</string>
<key>serviceOutputTypeIdentifier</key><string>com.apple.Automator.nothing</string>
<key>serviceProcessesInput</key><integer>0</integer>
</dict></dict></plist>"#
    );
    vec![
        Entry {
            path: dir.join("document.wflow"),
            text: workflow,
            executable: false,
        },
        Entry {
            path: dir.join("Info.plist"),
            text: info,
            executable: false,
        },
    ]
}
pub(super) fn remove_empty_bundle(path: &Path) {
    if let Some(dir) = path.parent()
        && fs::remove_dir(dir).is_ok()
        && let Some(bundle) = dir.parent()
    {
        let _ = fs::remove_dir(bundle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_are_shell_and_xml_escaped() {
        let tmp = tempfile::tempdir().unwrap();
        let files = entries(
            tmp.path(),
            Path::new("/My & 'Other' Folder/mzip.app/Contents/MacOS/mzip-ui"),
            ShellAction::ExtractSmart,
        );
        let mut plan = ChangePlan::new("test");
        assert!(files[0].text.contains("&amp;"));
        assert!(files[0].text.contains("--shell mzip.extract.smart \"$@\""));
        for e in &files {
            e.apply(true, false, &mut plan).unwrap();
            assert!(e.owned().unwrap());
            #[cfg(target_os = "macos")]
            assert!(
                std::process::Command::new("/usr/bin/plutil")
                    .arg("-lint")
                    .arg(&e.path)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        for e in &files {
            e.apply(false, false, &mut plan).unwrap();
            remove_empty_bundle(&e.path);
        }
        assert!(fs::read_dir(tmp.path()).unwrap().next().is_none());
    }
}
