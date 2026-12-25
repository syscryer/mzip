# installer/ — mzip 安装与系统集成

当前状态：已提供 Inno Setup 安装脚本 `mzip.iss`，默认按当前用户安装，
为 zip/7z/tar/gz/bz2/xz/zst/zstd/lz4/tgz/tbz/tbz2/txz/tzst/iso/udf/rar 共 17 种扩展注册右键动作与
打开方式。新增的 ISO、UDF、RAR 只支持读取，安装包构建需 Rust 1.96 或更高版本。
历史 HKCU 写入与注销验收覆盖原有扩展名。新增扩展名已验证注册计划，
仍待安装、升级和卸载实测。正式发布前还需配置受信任的发行证书并完成 HKLM 实机验证。

`explorer/` 提供 Windows 11 新版右键菜单（IExplorerCommand + 稀疏 MSIX
包，任务清单 P3-5），与上面的经典静态 Verb 并存，见下文「Windows 11
新版菜单」。

## 一键签名打包

Windows x64 需要 Rust MSVC 工具链、Windows SDK 和 Inno Setup 6。
从仓库根目录运行以下命令。签名需要能访问 DigiCert 时间戳服务。

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File installer\build-signed.ps1
```

脚本默认在 `Cert:\CurrentUser\My` 中查找唯一有效且带私钥的 `CN=mzip` 自签名代码签名证书。
首次在开发机上使用且缺少证书时，可单独运行
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File installer\explorer\package.ps1 -Command make-cert`。
这个命令会请求管理员授权并将开发证书加入本机受信任人。打包本身不会修改信任设置或安装程序。

脚本先运行 `build-release.ps1`，再在独立目录中签名两个 EXE、右键菜单 DLL、注册脚本和稀疏 MSIX。
Inno Setup 编译时调用同一份 `sign-file.ps1` 对卸载器和安装器签名。
每个文件均使用 SHA-256 和 RFC 3161 时间戳，并检查 Windows 验签结果、时间戳和证书指纹。
任一步失败即停止。全部通过后，安装包和同名 `.sha256` 文件写入
`installer\output\<日期-时间-毫秒>\`，原有编译产物和历史安装包保留。

更换证书时，先用 `Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert` 查看可用证书。
在打包命令末尾加上 `-Thumbprint <40位证书指纹>`，指纹不含空格。
脚本会将证书主体写入暂存的 MSIX 清单，源清单保持不变。
切换发布者可能改变包身份，发行前应验证旧版右键菜单的升级和注销。
开发证书仅用于测试，时间戳不会让其他电脑自动信任它。私钥无需导出到项目中。

## 职责划分

Windows x64 MSVC Release 构建通过 `.cargo/config.toml` 静态链接 MSVC C
运行库，避免在目标电脑上因未安装 Visual C++ Redistributable 而缺少
`VCRUNTIME140.dll`。生成安装包前必须使用该项目配置重新构建程序。

### 构建路径与发布检查

直接运行 `cargo build --release` 可能在程序中留下依赖源文件的绝对路径。
分发前在项目根目录执行下列命令，签名打包时无需重复执行。

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File installer\build-release.ps1
```

脚本通过临时 Cargo 配置向 rustc 追加路径映射，覆盖用户目录、Rust 工具链、Cargo 缓存和项目目录。
为保留项目中的静态 CRT 设置，运行前请清除当前会话中覆盖编译参数的 `RUSTFLAGS` 和 `CARGO_ENCODED_RUSTFLAGS`。
`check-paths.ps1` 在编译后、签名前检查 UTF-8 和 UTF-16LE 路径。发现构建机目录时停止，不打印命中内容。
检查只覆盖已知路径模式。发布前仍需复核包内资源、第三方声明和证书公开信息。
不要上传整个 `target` 目录、PDB、临时构建配置或旧版测试包。

- `mzip.exe`（`crates/mzip-cli`）：安装注册及终端命令入口，只解析参数并分派，不启动任何外部压缩程序。
- `mzip-ui.exe`（`crates/mzip-ui`）：对话框与压缩包浏览。`open`、
  `compress --dialog`、`extract --pick-dest` 由 mzip.exe 定位同目录
  mzip-ui.exe 并转交启动参数（`--compress-dialog` /
  `--extract-pick-dest` / 位置参数）；找不到 UI 时返回明确错误并写日志。
- `crates/mzip-platform`：跨平台系统集成抽象与 Windows 注册表变更计划
  （`ChangePlan`）。**注册表键位布局以
  `mzip-platform::windows::plan` 为唯一事实来源**，布局调整必须先改那里。
- `installer/`：文件复制、快捷方式、升级与配置保留。脚本内不维护第二份
  注册表键表，安装后调用 `mzip.exe platform register-menu` 与
  `register-associate <全部扩展>`，卸载前调用 `platform unregister-all`，
  保证与 plan 不漂移。

## 统一入口协议

右键菜单与文件关联的命令一律指向 GUI 的 `mzip-ui.exe`（控制台的
`mzip.exe` 从资源管理器拉起会弹 cmd 窗口，GUI 程序则任何情况下不会）；
进度在界面内显示：

| 右键菜单项     | 命令                                                        |
| -------------- | ----------------------------------------------------------- |
| 压缩为 ZIP     | `mzip-ui.exe --compress-direct "%1.zip" "%1"`               |
| 压缩为 7z      | `mzip-ui.exe --compress-direct "%1.7z" "%1"`                |
| 添加到压缩包   | `mzip-ui.exe --compress-dialog "%1"`                        |
| 智能解压       | `mzip-ui.exe --extract-smart "%1"`                          |
| 文件校验       | `mzip-ui.exe --checksum "%1"`                               |
| 解压到当前目录 | `mzip-ui.exe --extract-here "%1"`                           |
| 解压到同名目录 | `mzip-ui.exe --extract-direct "%1"`                         |
| 解压到指定目录 | `mzip-ui.exe --extract-pick-dest "%1"`                      |
| 打开压缩包     | `mzip-ui.exe --open "%1"`                                   |

Windows 11 级联菜单可以同时传入多个归档路径。选择“解压到指定目录”可切换分别建目录或合并解压。
“设置 → 右键菜单”可管理项目显隐和级联菜单顺序，经典菜单顺序由 Windows 决定。
“设置 → 文件操作”可调整 ZIP 旧文件名编码、解压完成提示和自动打开目录。

目录背景（资源管理器空白处右键）使用 `%V` 占位符，仅注册压缩类动作；
解压 / 打开类动作挂在每个扩展名的 `SystemFileAssociations\.<ext>` 下。
具体键位、ProgID 与卸载键见 `mzip-platform::windows::plan` 的模块文档。
`mzip.exe` 的同名子命令（`open` / `extract --here` / `compress --dialog`
等）保留给终端使用，菜单不再经过它。

## 注册范围

- 每用户（默认）：`HKCU\Software\Classes`，无需管理员。
- 全局：`HKLM\Software\Classes` 与 HKLM 卸载键，需要管理员。
- 文件关联由桌面程序通过 `OpenWithProgids` 和 `RegisteredApplications` 注册。
  对应的 `Capabilities` 和 ProgID 共用 mzip 名称及图标。Windows 11 右键菜单稀疏包不再声明文件关联。
  安装器清理该安装路径下旧版程序的显示名缓存。若系统仍记住旧包，请在「默认应用」重新选择 mzip。
- 扩展名集合：`zip 7z tar gz bz2 xz zst zstd lz4 tgz tbz tbz2 txz tzst iso udf rar`，与
  `default_archive_extensions()` 及 `ArchiveFormat::detect` 保持一致。

## 卸载与升级

- 卸载流程调用 `mzip.exe platform unregister-all`（或安装器等效逻辑）
  移除右键菜单、文件关联与卸载项，保留用户配置。
- 升级只替换程序文件并保持注册项指向不变；注册项布局变更时需要
  迁移脚本。

## 验证

- 预览计划：`mzip.exe platform register-menu --dry-run`、
  `register-associate --dry-run zip 7z ...`、`register-uninstall --dry-run`、
  `unregister-all --dry-run`；去掉 `--dry-run` 即真实写入（HKCU 无需管理员）。
- 手动运行 `ISCC.exe installer\mzip.iss` 可编译未签名安装器，需事先构建 Release 和稀疏包。
  需要签名时使用上方的一键打包命令。
- 已实机验证的闭环：HKCU 注册 → `reg query` 逐项核验键位与 command
  值 → 含空格安装路径下压缩 / 解压 / 打开 / 对话框转交命令实操 →
  `unregister-all` 后 mzip 键值零残留、其他软件的 OpenWith 项保留。

## Windows 11 新版菜单（`explorer/`，P3-5）

一键打包会重新生成右键菜单资源。手动构建时，修改应用图标后先执行
`package.ps1 -Command pack` 和 `-Command sign`，再编译安装包。
打包脚本使用 `installer/icons/m-*.png` 生成 14 种尺寸的任务栏图标，并通过 Windows SDK
的 MakePri 将默认、深色和浅色资源关联到 `assets/logo-44.png`。注册时从同一份 MSIX
提取外部图标。即使清单已设置透明背景，缺少主题变体仍可能导致任务栏显示系统色底板。
详见[微软应用图标规范](https://learn.microsoft.com/en-us/windows/apps/design/style/iconography/app-icon-construction)。

经典静态 Verb 在 Windows 11 里被折叠进「显示更多选项」；要在新版菜单
直接出现「mzip ▸」级联项（NanaZip / 360压缩 形态），必须走
`IExplorerCommand` COM DLL + 稀疏 MSIX 包：

- DLL：`crates/mzip-explorer`（cdylib，`mzip_explorer.dll`）。根命令
  `GetFlags` 返回 `ECF_HASSUBCOMMANDS`，Win11 XAML 宿主据此调用
  `EnumSubCommands` 构建级联；图标引用 `<dll>,0`（内嵌品牌图标按枚举
  索引取第一个）。子命令按选中集动态决定可见性、标题与参数（纯逻辑
  在 `mzip-explorer/src/menu.rs`，格式识别使用
  `ArchiveFormat::detect`），Invoke 启动同目录 `mzip-ui.exe`。
- 清单与打包：`explorer/mzip.appxmanifest`（`Application Executable` 指向
  **GUI 的 mzip-ui.exe**，仅为资源管理器菜单提供包身份；Identity
  `mzip.Explorer` / Publisher `CN=mzip`；`com:SurrogateServer` 声明
  DLL（STA）；`desktop4:ItemType Type="*"` 挂所有文件、
  `desktop5:ItemType Type="Directory"` 挂目录——目录类型必须用
  desktop5 命名空间；Verb Id 只允许字母数字；`uap10:AllowExternalContent`
  为稀疏包必填）。`explorer/package.ps1` 子命令：
  `make-cert`（自签名开发证书 CN=mzip + 导入 LocalMachine\TrustedPeople，
  一次 UAC）→ `pack`（MakePri 和 MakeAppx /nv）→ `sign`（signtool SHA256）→
  `register`（`Add-AppxPackage -ExternalLocation <目录>`，默认
  `target\release`）→ `unregister` → `restart-explorer`。
- 本机验证闭环（2026-09-20）：注册后 zip / 普通文件 / 目录右键均出现
  「mzip ▸」级联与动态命名（添加到 "测试目录.zip"、解压到 "归档 件\"），
  解压到当前 / 同名目录、添加到 zip、打开（拉起 mzip-ui）逐项实测通过，
  图标为品牌图标；`unregister` 后菜单消失且不影响其他软件项，重新
  注册并重启 Explorer 后恢复。
- Inno Setup 已把 DLL、稀疏 MSIX、注册脚本和图标资源纳入安装包，并提供
  默认不勾选的「Windows 11 新版级联右键菜单」任务；选中后执行
  `Add-AppxPackage -ExternalLocation`，卸载时执行 `Remove-AppxPackage`。
- 已知边界：开发 MSIX 的自签名证书仅本机可信，正式分发必须换成受信任的
  代码签名证书；DLL 更新后 Explorer 有缓存，需 `restart-explorer` 或结束
  dllhost；卸载后同会话内重装可能需要重启 Explorer 菜单才恢复。
