# MITM Desktop

基于 Zed GPUI（`gpui-pre` + `gpui-component`）构建的跨平台原生 HTTPS MITM 抓包与 Stub 调试桌面客户端，内置 [rust_http_proxy](https://github.com/arloor/rust_http_proxy) 代理引擎，同时支持连接远程 `rust_http_proxy` 实例进行管理。

## 核心能力

- **单进程内置代理 + 内存直连**：启动后自动在进程内拉起 `rust_http_proxy`，通过 `EmbeddedMitmHandle` 与 `broadcast` 通道在内存中直接读写记录、规则与实时事件（无需 loopback HTTP/SSE 或本地管理账号）。
- **菜单栏 / 系统托盘常驻**：macOS 顶部菜单栏与 Windows 系统托盘快捷控制（打开主窗口、Stub 规则、明文抓取开关、接管系统代理三态指示、连接管理、设置、开机自启、退出）；关窗自动隐藏并在后台保持代理运行，支持 `--background` 静默启动与单实例唤起（Windows 支持 `--quit` 优雅退出）。
- **系统代理接管与 CA 一键信任**：接管前自动保存原系统代理配置（Windows 同时落盘快照防异常退出断网），停用或退出时自动还原；自动检测并一键将 MITM CA 安装到当前用户信任库（无需管理员权限）。
- **三栏抓包工作区**：可拖拽分栏、解密域名后缀管理、URL 分类树、虚拟化请求列表、Request/Response 详情（Tree-sitter JSON 高亮、SSE 事件卡片、图片预览与缩放 Lightbox、原生导出与图片剪贴板）。
- **Stub 规则管理器**：规则拖拽排序、URL 匹配测试、Response / Upstream / Headers / ModHeader 模式、JSON 格式化与 `Cmd/Ctrl+S` 保存。
- **请求重放（Replay）与多环境 Profile**：支持修改并经由代理或直连重放任意捕获请求；支持管理多个远程 `rust_http_proxy` 连接（支持自签 `--over-tls` 证书、本地 `0600` 凭据文件或系统钥匙串）。
- **语义化版本展示与自动更新**：工具栏、菜单栏/托盘与设置页展示编译期注入的版本号与 Git 信息（未发正式版自动附带 `+dev.<N>.g<sha>`）；支持启动与后台自动检查 GitHub Releases、SHA-256 校验下载，并在 macOS `.app` 与 Windows 用户安装目录内一键替换重启更新。

## 构建与打包

需要 Rust **1.90.0+**。

### 运行与构建

```bash
# 开发运行
cargo run

# 发布构建
cargo build --release
```

### macOS 打包

```bash
# 输出 dist/MITM Desktop.app
bash scripts/package-macos-app.sh

# 可选：指定本地代码签名证书以保持钥匙串信任稳定
MACOS_CODESIGN_IDENTITY="证书名" bash scripts/package-macos-app.sh
```

### Windows 打包与安装

```powershell
# 打包为 dist\MITM-Desktop-<版本>-windows-x64.zip
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1

# 打包并安装到当前用户（%LOCALAPPDATA%\Programs\MITM Desktop，无需管理员权限）
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1 -Install

# 卸载（保留用户数据目录）
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1 -Uninstall
```

## 与本地 `rust_http_proxy` 联调

默认情况下 `Cargo.toml` 通过 Git 依赖引用 `rust_http_proxy`。如果需要在本地同时修改 `rust_http_proxy`（例如调整 `mitm_embedded` 接口）与桌面端，可复制示例配置启用本地路径覆盖（该文件已在 `.gitignore` 中忽略）：

```bash
cp .cargo/config.toml.example .cargo/config.toml
```

## 常用快捷键

- `Cmd/Ctrl+W`：隐藏主窗口到菜单栏/托盘（macOS 上 `Cmd+Q` 同为隐藏，彻底退出请通过托盘菜单）
- `Cmd/Ctrl+,`：打开设置
- `Cmd/Ctrl+F` 或 `/`：聚焦搜索
- `Cmd/Ctrl+R` / `F5`：刷新记录；`Cmd/Ctrl+K`：清空记录
- `Cmd/Ctrl+E`：切换明文抓取；`Cmd/Ctrl+P`：切换系统代理
- `Cmd/Ctrl+S`：打开 Stub 规则；`Cmd/Ctrl+L`：打开最近请求
- `j` / `k` / `↑` / `↓`：切换选中记录；`Esc`：逐级关闭弹窗/详情

## License

Dual-licensed under `Apache-2.0 OR BSD-2-Clause`.
