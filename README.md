<div align="center">

<img src="installer/icons/m-256.png" width="88" alt="mzip">

# mzip

**本地压缩与归档管理工具 · Windows / macOS / Linux**

[快速开始](#快速开始) · [格式支持](#格式支持) · [命令行示例](#命令行示例) · [跨平台发布](docs/发布流程.md) · [Windows 签名](installer/README.md) · [许可证](#许可证)

</div>

mzip 提供 GPUI 桌面界面和命令行工具。当前源码支持 Windows 资源管理器右键菜单、macOS Finder 快速操作和 Linux 文件管理器菜单。压缩和解压由程序内置的后端完成，无需安装其他压缩软件。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/browse-dark.png">
  <img src="docs/screenshots/browse.png" alt="Windows 版 mzip 浏览海岸旅行.zip，显示文件夹、文件大小、类型和修改日期">
</picture>

<details>
<summary>查看更多 Windows 版截图 · 压缩、解压与外观设置</summary>

**创建压缩包**　选择格式和压缩级别，按需设置分卷大小、注释和密码。

<p align="center">
  <img src="docs/screenshots/compress.png" width="510" alt="将照片文件夹压缩为 ZIP，使用标准压缩级别，不分卷">
</p>

**解压文件**　选择目标目录和同名文件处理方式。解压未加密的文件时，窗口会隐藏密码框。

<p align="center">
  <img src="docs/screenshots/extract.png" width="510" alt="深色模式下解压海岸旅行.zip 的全部内容，遇到同名文件时自动重命名">
</p>

**自定义外观**　切换主题和强调色，调整背景质感、界面缩放和列表密度。

![外观设置页选用了深蓝主题、紫罗兰强调色和 Mica 背景](docs/screenshots/appearance.png)

</details>

## 主要功能

- 在多个标签页浏览目录和压缩包，搜索、排序并选择文件解压。
- 智能解压时保留归档已有的单一顶层目录。批量解压可分别输出或合并到同一目录。
- 切换 ZIP 文件名编码，读取按字节拆分的 ZIP 和 7z 分卷，从 `.001` 首卷打开。
- 计算和比对 SHA-256、BLAKE3、MD5 和 CRC32。界面支持浅色、深色、跟随系统及可调列表密度。

## 格式支持

下表对应当前源码，均支持浏览、测试和解压。Zstandard、LZ4 和桌面版单文件压缩为未发布功能，v0.1.2 尚未包含。「编辑」包括向已有归档追加文件、重命名和删除条目。

| 格式 | 可打开的扩展名 | 创建 | 编辑 | 说明 |
| --- | --- | --- | --- | --- |
| ZIP / ZIP64 | `.zip` | 桌面版、命令行 | 支持 | 可创建 AES-256 加密包，兼容读取传统 ZipCrypto |
| 7z | `.7z` | 桌面版、命令行 | 支持 | 可选固实压缩、内容加密和文件名加密，编辑时需要重新压缩 |
| RAR 4 / 5 | `.rar` | 不支持 | 不支持 | 可读取常见加密包和分卷包，部分压缩算法和分卷组合受限 |
| TAR | `.tar` | 桌面版、命令行 | 不支持 | 可将多个文件和目录打包，不压缩数据 |
| TAR + Gzip | `.tar.gz`、`.tgz` | 桌面版、命令行 | 不支持 | 桌面版生成 `.tar.gz` |
| TAR + Bzip2 | `.tar.bz2`、`.tbz`、`.tbz2` | 桌面版、命令行 | 不支持 | 桌面版生成 `.tar.bz2` |
| TAR + XZ | `.tar.xz`、`.txz` | 桌面版、命令行 | 不支持 | 桌面版生成 `.tar.xz` |
| TAR + Zstandard | `.tar.zst`、`.tar.zstd`、`.tzst` | 桌面版、命令行 | 不支持 | 桌面版生成 `.tar.zst` |
| TAR + LZ4 | `.tar.lz4` | 桌面版、命令行 | 不支持 | 使用标准 LZ4 帧 |
| Zstandard / LZ4 | `.zst`、`.zstd`、`.lz4` | 桌面版、命令行 | 不支持 | 单文件，支持连续多帧 |
| Gzip / Bzip2 / XZ | `.gz`、`.bz2`、`.xz` | 桌面版、命令行 | 不支持 | 单文件 |

在压缩窗口只选一个普通文件时，可以直接选 Zstandard、LZ4、Gzip、Bzip2 或 XZ。解压时会去掉最后一个压缩后缀，例如 `notes.txt.zst` 还原为 `notes.txt`。选中目录或多个文件时，请选 TAR.ZST、TAR.LZ4 等打包格式。
| ISO / UDF 光盘镜像 | `.iso`、`.udf` | 不支持 | 不支持 | 可提取 ISO 9660、Joliet、Rock Ridge 和受支持的 UDF 文件系统中的文件 |

### 分卷、密码和文件名

- **打开分卷**　把所有分卷放在同一目录，打开 `example.zip.001`、`example.7z.001` 或 RAR 首卷（如 `example.part1.rar`）。ZIP 和 7z 支持按字节切分的连续编号分卷，不支持传统 ZIP 的 `.z01` 布局。单独的 `example.001` 无法识别格式。
- **创建分卷**　在桌面版选择 ZIP 或 7z，填写每卷大小（MB）。桌面版以只读方式打开分卷。
- **隐藏文件名**　创建 7z 时输入密码并勾选「加密文件名」。ZIP 加密后仍能看到文件名。
- **纠正 ZIP 文件名乱码**　可从自动识别切换到 UTF-8、GB18030（兼容 GBK）、Shift_JIS 或 CP437。手动指定编码时只读，切回自动识别后可编辑普通 ZIP。

镜像测试检查目录和文件数据是否可读，不能验证镜像来源或检测所有内容改动。mzip 不提供挂载和刻录。更多兼容性限制见[格式兼容性与性能测试](docs/mzip-格式与性能复核.md)。

### 在两个压缩包之间复制或移动

当前源码中，选中条目后，从「编辑」菜单选择「复制到压缩包」或「移动到压缩包」。目标必须是另一个已有的同格式普通包，即 ZIP 到 ZIP 或 7z 到 7z。操作保留包内路径，遇到同名文件或路径冲突时整批停止。两端均为加密 7z 时需使用相同密码。传统 ZipCrypto 条目可读取，无法保留加密标记的编辑操作会被拒绝。

移动时需要为两个包的重写结果预留空间。7z 还需要临时存放选中项解压后的内容。若文件占用等原因导致替换失败，mzip 会尝试恢复原包。若提示恢复失败，请保留提示中列出的备份目录及其中的 `recovery-map.txt`。

## 快速开始

[GitHub Releases](https://github.com/syscryer/mzip/releases) 提供已发布的版本。Windows x64 可选安装包或便携 ZIP，macOS Apple 芯片版可选 DMG 或应用 ZIP，Linux x64 可选 DEB 或 tar.gz。macOS 和 Linux 目前为实验性支持。安装方法、签名状态和校验步骤见[发布流程](docs/发布流程.md)。

### 从源码运行 Windows 版

在 Windows x64 安装 Rust 1.96 或更高版本的 MSVC 工具链、Visual Studio C++ 生成工具及 Windows SDK。打开 PowerShell，克隆仓库后启动桌面版。已有源码时，在项目根目录执行最后一条命令。

```powershell
git clone https://github.com/syscryer/mzip.git
cd mzip
cargo run --locked -p mzip-ui
```

### 从源码运行 macOS 和 Linux 版

macOS Apple 芯片版需要 Xcode 命令行工具。Linux x64 版的构建依赖见[发布工作流](.github/workflows/release.yml)中的 `Install Linux desktop dependencies` 步骤。安装 Rust 1.96 或更高版本后，在项目根目录运行以下命令。

```sh
cargo run --locked -p mzip-ui
```

在「设置 → 右键菜单」中启用当前用户的文件管理器操作。建议先把应用放到固定位置，菜单会记录应用路径。Finder 打开方式需要安装应用包。详见[各平台系统集成](docs/发布流程.md#桌面集成)。

### 构建 Windows Release 版本

以下脚本在 `target\release` 下生成桌面程序、命令行工具和资源管理器扩展。脚本重映射构建机路径并检查输出，不需要签名证书。

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File installer\build-release.ps1
.\target\release\mzip-ui.exe
```

制作 Windows 安装包另需 Inno Setup 6。包含 Windows 11 新版右键菜单的完整安装包还需代码签名证书。开发用自签名证书仅适用于配置了信任的测试机。参见[签名、安装和系统集成](installer/README.md)。

## 命令行示例

完成 Release 构建后，在仓库根目录运行以下示例。省略 `-f` 时，命令行会按 `-o` 的扩展名选择格式，未指定输出路径或无法识别后缀时默认 ZIP。

```powershell
.\target\release\mzip.exe compress -f zip -o target\sample.zip README.md
.\target\release\mzip.exe test target\sample.zip
.\target\release\mzip.exe extract -d target\sample-out target\sample.zip
.\target\release\mzip.exe compress -o target\docs.tar.zst docs
.\target\release\mzip.exe compress -o target\README.md.lz4 README.md
.\target\release\mzip.exe --help
```

## 测试与反馈

```powershell
cargo test --workspace --locked
```

macOS 和 Linux 测试时请在命令末尾加上 `--exclude mzip-explorer`，跳过 Windows 资源管理器扩展。

反馈问题时请说明操作系统版本、CPU 架构、归档格式、复现步骤和预期结果。请用虚构文件复现，去除截图和日志中的客户标识、个人路径及凭据。不要上传真实客户归档或密码。

## 许可证

mzip 自有代码可选择按 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可证使用。第三方组件保留各自的许可条件，参见 [Lucide 图标许可](crates/mzip-ui/assets/icons/LICENSE-Lucide.txt) 和[归档格式组件声明](installer/format-notices.txt)。
