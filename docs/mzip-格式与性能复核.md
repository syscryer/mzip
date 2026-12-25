# mzip 格式与性能复核

2026-12-19，Windows x64 MSVC，Rust 1.99。新增只读后端依赖 libmkiso，构建桌面版与 CLI 需要 Rust 1.96 或更高版本。光盘镜像与 RAR 均在进程内读取。

## 功能范围

| 文件 | 打开、解压、测试 | 创建和编辑 |
| --- | --- | --- |
| ZIP、7z | 支持，支持密码和首卷 | 支持。7z 创建和追加保留空目录，编辑需重新压缩 |
| TAR、TGZ、TBZ、TBZ2、TXZ、TAR.GZ、TAR.BZ2、TAR.XZ、TAR.ZST、TAR.ZSTD、TZST、TAR.LZ4 | 支持 | 桌面版和 CLI 支持创建 TAR 及其组合格式 |
| GZ、BZ2、XZ、ZST、ZSTD、LZ4 | 支持单文件解压 | 桌面版和 CLI 支持创建 |
| ISO、UDF | 支持 ISO 9660、Joliet、Rock Ridge 及受支持的 UDF 镜像，双文件系统优先 UDF | 只读，无挂载和刻录 |
| RAR | 常见 RAR 4 和 RAR 5，支持内容或文件名加密，分卷从首卷打开 | 只读 |

使用 Ctrl 或 Shift 选择条目后，点「解压到」按包内原路径提取。选中目录时包含其全部子项，没有选择时提取整个归档。改变搜索条件会清空选择。同名文件默认自动重命名，也可选跳过或覆盖。

镜像测试读取目录及普通文件数据，不能检测所有内容篡改。遇到链接与特殊条目，新的只读后端跳过并记录。RAR 兼容性取决于解码库，部分旧算法、固实续块、混合密码或新版本编码可能不支持。解码库另有资源上限，例如无密码路径下 RAR 单文件默认 8 GiB，UDF 常规文件合计 32 GiB。未验证所有实际 Windows 安装介质。

## 性能与验证

- 批量选择超过 8 项时按任务构建一次路径哈希集合，匹配本项及父目录。用优化编译的 Rust 程序直接调用核心的逐项匹配与批量匹配方法。25,000 个文件分布在 200 个目录，每隔 5 个选择 1 个，5 轮都匹配 5,000 项。中位耗时从 276.69 ms 降至 1.23 ms，包含索引构建。此结果只衡量条目筛选。
- GPUI 列表与网格只渲染可见行。搜索和排序复用小写名称索引，继续输入时在已有匹配集内筛选。7z 提取预检使用借用的元数据。
- 用 pycdlib 生成普通 ISO 9660、Joliet、Rock Ridge、UDF 混合镜像，Release CLI 测试和提取均成功，文件内容逐字节一致。另用单文件 1 GiB ISO 在本机跑一次，测试 0.42 秒，提取 1.06 秒，独立 SHA-256 比对一致。该样本大部分为零，可能命中系统缓存，不代表实际磁盘吞吐或压缩算法速度。
- 使用 rar-reader 自带的 libarchive 样本，验证 RAR 4、RAR 5 压缩、固实和多卷固实文件。缺密码和截断样本按预期报错。自动化测试还覆盖中文、选取子树、空目录、取消、输出上限、路径穿越、覆盖冲突、源包保护和 CRC 失败保留旧文件。
- GPUI 的十万条目回归测试覆盖目录索引和增量搜索，旧界面的基准值不适用于新版。
- Windows Release 桌面程序用十万条目 ZIP 验证了列表滚动、网格切换与搜索。`file9999` 匹配 11 项。文件名索引会额外占用内存，大范围搜索仍需构造和排序命中行。
- Release CLI 读取 rars 测试集提供的 RAR 4 内容加密和文件名加密样本，解压文件与样本预期一致。另用 Python 标准库生成单流和多流 TAR.XZ、按 2,037 字节切分的 ZIP，均通过测试和提取内容比对。后端测试覆盖 RAR 4、RAR 5 的内容和文件名加密、正确密码、错误密码与缺密码。

## 读取、搜索与拖放

- 打开 `.zip.001` 或 `.7z.001` 时按逻辑偏移访问各卷，列举、测试、解压不再合成临时单包。此处支持按字节切分的连续编号文件，未扩展到传统 ZIP 的 `.z01` 布局。7z 分卷编辑仍需写出重压后的新包并重新切分。重命名、删除和追加共用写回流程，不会移除同目录下独立的同名普通包。
- TAR.XZ 通过 lzma-rust2 流式创建、列举、测试和解压。解压仍需顺序解码全部数据，256 MiB 的解码内存上限可能拒绝大字典文件。所选文件先写入目标目录下的临时文件，校验尾部后逐项替换，失败可能留下新建的空目录。独立 XZ 文件使用同一个编解码器。
- Zstandard 静态链接，解码窗口上限 128 MiB。LZ4 使用标准帧，不支持旧式帧和裸块。两种格式都支持多帧串联，不提供外部字典。创建时写入内容校验和，读取未带校验和的第三方文件时无法发现所有数据改动。LZ4 的快速、标准和最大档分别使用 64 KiB、256 KiB 和 4 MiB 的块，未使用 LZ4 HC。两种格式的仅存储档按快速压缩处理。
- TAR.ZST 和 TAR.LZ4 先验证压缩流尾部，再替换目标文件。在 Windows x64 上使用合成文本与 TAR 测试，mzip 与系统 libzstd、liblz4 双向编解码的内容一致。
- 7z 创建和追加保留空目录，固实压缩按顺序打开源文件，数据读取过程中可取消。解压时可关闭 `keep_empty_dirs`。
- 浏览目录和打开归档使用独立的异步读取任务，完成后直接更新当前页。读取期间保留原列表，不显示加载遮罩。快速切换时丢弃过期结果。压缩、解压等任务超过 220 毫秒后才显示进度。
- 打开文件名加密的归档时，在解压面板输入密码后重新打开。仅内容加密时，可直接在面板输入密码再解压。命令行的 `mzip test --password-stdin 文件.rar` 和 `mzip extract --password-stdin -d 目标 文件.rar` 从标准输入读取一行密码。建议通过管道提供，终端直接输入可能回显。无密码使用 rar-reader，提供密码时使用 rar-rs。
- 拖入单个支持的归档会打开它。其他文件会进入压缩或追加对话框。将选中项拖到窗口外时，按住鼠标直到出现复制指针。包内条目先解到独立临时目录，正常退出时清理。
- Windows 拖入使用 GPUI，拖出使用系统 OLE 数据对象。尚未手工验证与资源管理器的完整拖放过程。

## 修改文件

- 工作区的 `Cargo.toml`、`Cargo.lock`。
- `crates/mzip-core/src/` 下的 `format.rs`、`options.rs`、`lib.rs`、`volume.rs`。
- 新增 `crates/mzip-format-readonly/` 下的 `Cargo.toml`、`src/lib.rs`、`src/reader.rs`、`tests/readonly.rs`。
- `crates/mzip-format-7z/` 下的 `src/backend.rs`、`src/edit.rs`、`src/lib.rs`、`src/volume.rs`、`tests/sevenz_backend.rs`。
- `crates/mzip-format-tar/` 下的 `Cargo.toml`、`src/backend_tar.rs`、`src/codec.rs`、`src/lib.rs`、`tests/tar_backend.rs`。
- `crates/mzip-format-zip/src/` 下的 `backend.rs`、`extract.rs`、`remove.rs`、`verify.rs`、`volume.rs`。
- `crates/mzip-cli/` 下的 `Cargo.toml`、`src/args.rs`、`src/run.rs`。
- `crates/mzip-ui/` 下的 `Cargo.toml`、`build.rs` 和 `src/`。旧界面、原型和独立演示程序已移除。
- `crates/mzip-platform/` 下的 `Cargo.toml`、`src/lib.rs`、`src/drag.rs`、`src/fileicon.rs`、`src/integration.rs`、`src/window.rs`、`src/windows/mod.rs`、`src/windows/plan.rs`。
- `installer/` 下的 `README.md`、`mzip.iss`、`explorer/mzip.appxmanifest`、`format-notices.txt` 和本复核文档。

## 验证命令和结果

- `cargo.exe fmt --all -- --check` 通过。
- `cargo.exe clippy --locked --offline --workspace --all-targets -- -D warnings` 通过。
- `cargo.exe test --locked --offline --workspace` 通过。新版测试包含多格式创建与选择性提取、临时预览、外观持久化、启动参数和十万条目索引。
- `cargo.exe build --offline --locked --release -p mzip-ui -p mzip-cli -p mzip-explorer` 通过，产物在 `target/release/`。
- `git -c core.whitespace=cr-at-eol diff --check` 通过，兼容工作区原有 CRLF 行尾。
