; mzip Inno Setup installer.
; For a signed build run installer\build-signed.ps1.
; Manual unsigned setup build:
;   powershell -NoProfile -ExecutionPolicy Bypass -File installer\build-release.ps1
; Build and sign the sparse package before compiling the installer:
;   powershell -NoProfile -ExecutionPolicy Bypass -File explorer\package.ps1 -Command pack
;   powershell -NoProfile -ExecutionPolicy Bypass -File explorer\package.ps1 -Command sign

#define AppName "mzip"
#define AppVersion "0.1.2"
#define AppPublisher "mzip project"
#define AppExeName "mzip-ui.exe"
#define CliExeName "mzip.exe"
#define ArchiveExtensions "zip 7z tar gz bz2 xz zst zstd lz4 tgz tbz tbz2 txz tzst iso udf rar"

#ifdef MzipSignedDir
  #define BinDir MzipSignedDir
  #define PackageDir MzipSignedDir
  #define ScriptDir MzipSignedDir
#else
  #define BinDir "..\target\release"
  #define PackageDir "..\target\explorer"
  #define ScriptDir "explorer"
#endif

[Setup]
#ifdef MzipSignedDir
SignTool=mzip
SignedUninstaller=yes
#endif
AppId={{8F7D7A63-8F66-4E3C-9A74-7D8C6D1E8E6B}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\mzip
DefaultGroupName=mzip
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ChangesAssociations=yes
OutputDir=output
OutputBaseFilename=mzip-setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupIconFile=mzip.ico
UninstallDisplayIcon={app}\mzip.ico

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式："; Flags: unchecked
Name: "classicmenu"; Description: "启用经典资源管理器右键菜单"; GroupDescription: "系统集成："; Flags: checkedonce
Name: "associations"; Description: "注册压缩格式的“打开方式”"; GroupDescription: "系统集成："; Flags: checkedonce
#ifndef MzipClassicOnly
Name: "win11menu"; Description: "启用 Windows 11 新版级联右键菜单（需要可信签名）"; GroupDescription: "系统集成："; Flags: unchecked; Check: not IsAdminInstallMode
#endif

[Files]
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\mzip-ui\assets\icons\LICENSE-Lucide.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "format-notices.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\mzip-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\mzip.exe"; DestDir: "{app}"; Flags: ignoreversion
#ifndef MzipClassicOnly
Source: "{#BinDir}\mzip_explorer.dll"; DestDir: "{app}"; Flags: ignoreversion
#endif
Source: "mzip.ico"; DestDir: "{app}"; Flags: ignoreversion
#ifndef MzipClassicOnly
Source: "{#ScriptDir}\package.ps1"; DestDir: "{app}\explorer"; Flags: ignoreversion
Source: "{#PackageDir}\mzip.sparse.msix"; DestDir: "{app}\explorer"; Flags: ignoreversion
#endif

[Icons]
Name: "{autodesktop}\mzip"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\mzip.ico"; Tasks: desktopicon
Name: "{group}\mzip"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\mzip.ico"

[Run]
Filename: "{app}\{#CliExeName}"; Parameters: "platform register-menu{code:ScopeFlag}"; StatusMsg: "正在注册 mzip 右键菜单..."; Flags: runhidden waituntilterminated; Tasks: classicmenu
Filename: "{app}\{#CliExeName}"; Parameters: "platform register-associate{code:ScopeFlag} {#ArchiveExtensions}"; StatusMsg: "正在注册 mzip 文件关联..."; Flags: runhidden waituntilterminated; Tasks: associations
#ifndef MzipClassicOnly
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\explorer\package.ps1"" -Command register -ExternalLocation ""{app}"" -PackagePath ""{app}\explorer\mzip.sparse.msix"""; StatusMsg: "正在注册 Windows 11 新版右键菜单..."; Flags: runhidden waituntilterminated; Tasks: win11menu
#endif

[UninstallRun]
#ifndef MzipClassicOnly
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\explorer\package.ps1"" -Command unregister"; Flags: runhidden waituntilterminated skipifdoesntexist; RunOnceId: "mzip-unregister-win11"
#endif
Filename: "{app}\{#CliExeName}"; Parameters: "platform unregister-all{code:ScopeFlag}"; Flags: runhidden waituntilterminated; RunOnceId: "mzip-unregister-all"

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Code]
function ScopeFlag(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := ' --machine'
  else
    Result := '';
end;

// Clear only the stale display name for this installation. Never change UserChoice.
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    RegDeleteValue(HKCU, 'Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache',
      ExpandConstant('{app}\{#AppExeName}.FriendlyAppName'));
end;
