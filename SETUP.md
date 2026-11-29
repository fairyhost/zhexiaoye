# 环境搭建（开发运行与打包）

本机从零搭建「折小页」开发/打包环境的完整清单。已在 Windows 11 + tauri-cli 2.12.6 上验证。

## 一、需要安装的组件

| 组件 | 用途 | 安装方式 | 备注 |
|---|---|---|---|
| Node.js 18+ | npm 依赖、`@tauri-apps/cli` | 官网或 npmmirror | 本机已有 v22 |
| Rust stable（`x86_64-pc-windows-msvc`） | 编译 `src-tauri` | rustup（见下，建议走镜像） | `rustup-init.exe -y` 即可 |
| VS C++ 生成工具 2022 | Rust MSVC 工具链的链接器 + Windows SDK | 见下方 winget 命令 | 约 3–4 GB，最大的安装项 |
| WebView2 Runtime | 应用运行时 | Windows 10/11 系统自带 | 仅很老的 Win10 需手动装 |
| NSIS | 打包安装器 | **无需手动装**，`tauri build` 自动下载；国内网络建议预置（见第三节） | 本项目 `tauri.conf.json` 的唯一打包目标 |

安装 Build Tools 之前先检查是否已经装过（本机若装在非默认盘，C:\Program Files 下是看不到的）：

```powershell
& "C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe" -products Microsoft.VisualStudio.Product.BuildTools -property installationPath
```

有输出（例如 `D:\develop\vs-buildtools`）即已安装，跳过下面这步；无输出才安装（约 3–4 GB，静默完成）：

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools `
  --override "--quiet --wait --norestart --nocache --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

安装 Rust（国内镜像，工具链也走镜像）：

```powershell
$env:RUSTUP_DIST_SERVER = "https://mirrors.tuna.tsinghua.edu.cn/rustup"
$env:RUSTUP_UPDATE_ROOT = "https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup"
Invoke-WebRequest "https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe" -OutFile "$env:TEMP\rustup-init.exe"
& "$env:TEMP\rustup-init.exe" -y --default-toolchain stable
```

cargo 拉 crates.io 也建议配镜像（`%USERPROFILE%\.cargo\config.toml`）：

```toml
[source.crates-io]
replace-with = 'tuna'

[source.tuna]
registry = "sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/"
```

## 二、开发与打包

```bash
npm install        # 安装 @tauri-apps/cli（首次）
npm run dev        # 开发模式（热重载）
npm run build      # 打包 NSIS 安装包 → src-tauri/target/release/bundle/nsis/*.exe
```

首次 `npm run build` 时 cargo 会下载全部 Rust 依赖并全量编译（配了镜像约几分钟，之后增量）。

## 三、NSIS 预置（跳过 tauri build 的自动下载）

`tauri build` 打包时若本地没有 NSIS，会从 GitHub 下载约 2.4 MB 的 NSIS 包和一个 Tauri 插件 DLL——GitHub 直连慢/不稳时打包会卡在这一步。**提前把文件放到缓存目录，CLI 检测到就完全跳过下载。**

> 注意：不能用通用 NSIS 安装包（winget/官网版）替代。Tauri 会对缓存里的 `NSIS.exe` 和插件 DLL 做哈希校验，哈希不符会删掉重新下载，等于白装。必须用 Tauri 官方发布的这两个文件。

缓存位置（tauri-cli 2.12.6，`NSIS_PATH` 环境变量在此版本**不生效**）：

```
%LOCALAPPDATA%\tauri\NSIS\                          ← nsis-3.13.zip 解压内容
    └── Plugins\x86-unicode\additional\nsis_tauri_utils.dll   ← 额外的插件 DLL
```

一键预置脚本（PowerShell）：

```powershell
# 1. 下载 NSIS 3.13（GitHub 直连慢可先手动下载到 $env:TEMP 再跳过这一步）
Invoke-WebRequest "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip" -OutFile "$env:TEMP\nsis-3.13.zip"
# 2. 校验（应为 DB14F8AF2EA346B786C6AE19343F61AAF5E09B8E）
(Get-FileHash "$env:TEMP\nsis-3.13.zip" -Algorithm SHA1).Hash
# 3. 解压并摆放到缓存目录
Expand-Archive "$env:TEMP\nsis-3.13.zip" -DestinationPath "$env:TEMP\nsis-extract" -Force
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\tauri" | Out-Null
Move-Item "$env:TEMP\nsis-extract\nsis-3.13" "$env:LOCALAPPDATA\tauri\NSIS"
# 4. 补 Tauri 插件 DLL（应为 75197FEE3C6A814FE035788D1C34EAD39349B860）
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\tauri\NSIS\Plugins\x86-unicode\additional" | Out-Null
Invoke-WebRequest "https://github.com/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.5.3/nsis_tauri_utils.dll" -OutFile "$env:LOCALAPPDATA\tauri\NSIS\Plugins\x86-unicode\additional\nsis_tauri_utils.dll"
(Get-FileHash "$env:LOCALAPPDATA\tauri\NSIS\Plugins\x86-unicode\additional\nsis_tauri_utils.dll" -Algorithm SHA1).Hash
```

## 四、版本对应关系与维护

上述文件版本由 **tauri-cli 版本**决定（版本号内嵌在 `tauri-bundler` 源码里）：

| tauri-cli | NSIS | 插件 DLL |
|---|---|---|
| 2.12.6（本项目当前） | nsis-3.13（`DB14F8AF…`） | nsis_tauri_utils v0.5.3（`75197FEE…`） |

升级 `@tauri-apps/cli` 后若打包报 NSIS 校验失败或目录缺失，删除 `%LOCALAPPDATA%\tauri\NSIS` 让 CLI 按新版本自动重下，或查新版源码按同样的方式预置。

## 五、自检清单

```bash
node --version && npm --version          # Node 18+
cargo --version && rustc --version       # 1.100+ stable，host = x86_64-pc-windows-msvc
test -f "$LOCALAPPDATA/tauri/NSIS/makensis.exe" && echo NSIS-OK
```

## 六、常见问题

- **`npm run dev` 编译完秒退、无任何报错**：十有八九是已经有一个实例在跑（本项目是托盘常驻应用，默认无窗口，且开了单实例互斥——debug/release/安装版共用同一标识，互相冲突）。先看托盘和任务管理器里有没有 `zhexiaoye.exe`：托盘右键退出，或 `taskkill /IM zhexiaoye.exe /F`，再重新 dev。
- **链接器报错 `link.exe not found` / `MSVC ... not installed`**：Build Tools 没装好，或装时没勾「使用 C++ 的桌面开发」工作负载（`Microsoft.VisualStudio.Workload.VCTools`）。装完重开终端即可，rustc 会自动发现 MSVC，无需开发者命令行。
- **winget 装 Build Tools 报「安装程序失败，退出代码 1」且日志提示"Visual Studio 生成工具 2022 已安装"**：机器上已有实例注册（可能装在自定义盘符，如 `D:\develop\vs-buildtools`），不是错误。用第一节的 vswhere 命令确认路径即可。
- **MSVC 装在自定义路径**：rustc 通过 vswhere 自动发现，不要求装在 `C:\Program Files (x86)`，也无需手动配置。
- **VS Installer 里有个别包显示安装失败（VSix 1603）**：不影响 Rust/Tauri 构建。判断标准只有一个：`rustc` 能编译链接出 exe（`rustc t.rs` 编一个 `fn main(){}`）。缺的只是 IDE 相关组件。
- **`rustc` ICE（编译器崩溃）提示 `simplifying constant for the type system`**：rustc 1.100.0 在 `opt-level="s"/"z"` 下的已知问题。本项目 `Cargo.toml` 已用 `opt-level = 2` 绕过，不要改回去。
- **打包卡在 `Verifying NSIS package` 下载**：就是没预置 NSIS 又碰上 GitHub 慢。按第三节预置即可。
- **只下载校验失败反复重试**：确认用的是 Tauri 官方 release 的文件（哈希见上），不要用通用 NSIS 安装包。
