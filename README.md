<div align="center">

<img src="installer/icons/m-256.png" width="88" alt="mzip">

# mzip

**本地压缩与归档管理工具 · Windows / macOS / Linux**

[快速开始](#快速开始) · [格式支持](#格式支持) · [命令行示例](#命令行示例) · [跨平台发布](docs/发布流程.md) · [Windows 签名](installer/README.md) · [许可证](#许可证)

</div>

mzip 提供 GPUI 桌面界面和命令行工具，Windows 版还支持资源管理器右键菜单。压缩和解压由程序内置的 Rust 后端完成，无需安装其他压缩软件。

## 主要功能

- 在多个标签页浏览目录和压缩包，搜索、排序并选择文件解压。
- 智能解压时保留归档已有的单一顶层目录。批量解压可分别输出或合并到同一目录。
- 切换 ZIP 文件名编码，读取按字节拆分的 ZIP 和 7z 分卷，从 `.001` 首卷打开。
- 计算和比对 SHA-256、BLAKE3、MD5 和 CRC32。界面支持浅色、深色、跟随系统及可调列表密度。

## 格式支持

| 格式 | 打开、测试和解压 | 创建 | 修改已有归档 |
| --- | --- | --- | --- |
| ZIP、7z | 支持 | 支持 | 支持，受加密、编码及分卷方式限制 |
| TAR、TAR.GZ、TAR.BZ2、TAR.XZ | 支持 | 支持 | 不支持 |
| GZ、BZ2、XZ | 单文件 | 命令行 | 不支持 |
| ISO、UDF、RAR | 只读 | 不支持 | 不支持 |

镜像按文件系统读取，不提供挂载或刻录。RAR 的加密及分卷支持受解码库限制。详见[格式兼容性与性能测试](docs/mzip-格式与性能复核.md)。

## 快速开始

[GitHub Releases](https://github.com/syscryer/mzip/releases) 提供已发布的版本。Windows x64 可选安装包或便携 ZIP，macOS Apple 芯片版可选 DMG 或应用 ZIP，Linux x64 可选 DEB 或 tar.gz。macOS 和 Linux 目前为实验性支持。安装方法、签名状态和校验步骤见[发布流程](docs/发布流程.md)。

### 从源码运行 Windows 版

在 Windows x64 安装 Rust 1.96 或更高版本的 MSVC 工具链、Visual Studio C++ 生成工具及 Windows SDK。打开 PowerShell，克隆仓库后启动桌面版。已有源码时，在项目根目录执行最后一条命令。

```powershell
git clone https://github.com/syscryer/mzip.git
cd mzip
cargo run --locked -p mzip-ui
```

### 构建 Release 版本

以下脚本在 `target\release` 下生成桌面程序、命令行工具和资源管理器扩展。脚本重映射构建机路径并检查输出，不需要签名证书。

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File installer\build-release.ps1
.\target\release\mzip-ui.exe
```

制作 Windows 安装包另需 Inno Setup 6。包含 Windows 11 新版右键菜单的完整安装包还需代码签名证书。开发用自签名证书仅适用于配置了信任的测试机。参见[签名、安装和系统集成](installer/README.md)。

## 命令行示例

完成 Release 构建后，在仓库根目录把 README 压缩到构建目录，测试完整性并解压到单独的目录。

```powershell
.\target\release\mzip.exe compress -f zip -o target\sample.zip README.md
.\target\release\mzip.exe test target\sample.zip
.\target\release\mzip.exe extract -d target\sample-out target\sample.zip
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
