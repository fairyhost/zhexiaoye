# 折小页（zhexiaoye）

折页（zheye，Electron 版）的轻量化 Tauri 重构。目标：把 300MB 的安装体积压到个位数 MB，同时保留核心体验。

## 技术方案

- **壳**：Tauri 2（Rust 核心 + 系统 WebView2，不带浏览器内核）
- **前端**：直接复用折页的原生 HTML/CSS/JS 页面（widget / memo / gantt / ask），零框架
- **兼容层**：`ui/bridge.js` 保持 `window.widgetAPI / memoAPI / ganttAPI / askAPI` 签名不变，底层从 Electron IPC 换成 Tauri invoke/event，页面代码零改动
- **存储**：`%APPDATA%/com.fairyhost.zhexiaoye/` 下的 tasks.json / config.json，与折页同结构；临时文件 + 原子替换

## 已迁移（MVP）

- 透明、无边框、置顶、不进任务栏的桌面挂件窗口
- 挂件拖拽（Rust 主进程 16ms 光标轮询驱动，拖完记忆位置）、右键菜单
- 清单窗（无边框 + 自定义标题栏拖拽 + 图钉置顶，启动 1.5s 后预热实现首次点击零延迟）
- 清单窗贴挂件弹出（默认左侧，左放不下翻右侧，夹在工作区内）
- 甘特图窗口 + 图钉置顶
- 任务增删改查、完成勾选，多窗口实时同步（memo:state 事件广播）
- **尺寸切换**：右键菜单 → 尺寸（极小 100 / 小 140 / 中 200 / 大 280），自由态底边不动原地缩放，停靠中按停靠几何重排
- **贴边吸附**：拖到屏幕右缘顶住 500ms 自动吸附成"露出条"（全身 35% 宽）；沿边滑动、向外拖 24px 解除；两屏交界不吸附；重启恢复停靠姿态
- **悬停弹出**：吸附后鼠标移入弹出全身、移开收回（120ms 主进程看门狗 + 250ms 防抖冷却）；右键菜单可切"悬停弹出/固定收起"模式；收起态单击弹出，弹出态单击开关清单
- 系统托盘（显示清单 / 导出数据 / 导入数据 / 解除停靠 / 退出）
- **开机启动**：右键菜单勾选，写 HKCU Run 注册表（tauri-plugin-autostart）
- **数据导入导出**：右键菜单 / 托盘 → 数据备份；备份格式与折页互通（app: zheye / version: 1），合并式覆盖（未知字段不丢），导入前经**应用内 ask 确认窗**确认（启动时预热，即时弹出、无原生消息框的转圈光标延迟）并显示备份时间与任务数
- 数据目录自动创建 + 原子写盘

## 暂未迁移（后续迭代）

- 皮肤 manifest 运行时参数（尺寸档位/收起条比例目前硬编码在 main.rs，数值与折页一致，仅做多皮肤时才需要迁）
- NSIS 安装器"开机启动"勾选页（可用 installerHooks 自定义脚本实现，当前用应用内菜单勾选替代）

## 开发

```bash
npm install        # 安装 @tauri-apps/cli
npm run dev        # 开发模式（热重载）
npm run build      # 打包 NSIS 安装包（src-tauri/target/release/bundle/nsis/）
```

前提：Rust stable 工具链（rustup）、Node 18+、Windows 10/11（WebView2 随系统自带）。完整环境搭建步骤（含 Build Tools、NSIS 预置与国内镜像配置）见 [SETUP.md](./SETUP.md)。

## 目录结构

```
zhexiaoye/
├── ui/                  # 前端（复用折页页面 + bridge.js 兼容桥）
└── src-tauri/
    ├── src/main.rs      # Rust 核心：存储 / 命令 / 窗口 / 托盘
    ├── Cargo.toml
    ├── tauri.conf.json
    ├── capabilities/default.json   # 权限白名单
    └── icons/icon.ico
```
