# Steam Showcase Uploader (Steam 展柜一键上传工具 · Rust 开源版)

一个使用 **Rust** 编写、轻量级、完全开源透明的 Steam 个人资料长图展柜一键上传工具，支持 **艺术作品展柜**、**截图展柜** 与 **创意工坊展柜**。

## ✨ 特性

- **安全透明，不碰密码**：全程使用隔离的官方 Chrome / Edge 浏览器窗口登录 `steamcommunity.com`，不读取账号密码，不在本地明文存储 Refresh Token，无任何第三方服务器外连。
- **自动长图补丁**：上传 GIF 长图时在内存中自动将尾字节 `0x3B` 翻转为 `0x21`，并自动设置 `image_width=1000`、`image_height=1` 及空白标题，**绝不修改你的原始图片文件**。
- **支持三种展柜模式**：
  - **艺术作品展柜（Artwork）**：通过 CDP 自动化操作官方 `steamcommunity.com/sharedfiles/edititem/767/3/` 表单完成提交。
  - **截图展柜（Screenshot）**：复用 `steamcommunity.com/chat/` 的 Steam CM WebSocket 会话直传至 Steam Cloud 并自动修正 `1000×1` 尺寸。
  - **创意工坊展柜（Workshop）**：复用 Steam CM WebSocket 通道直传发布为《Spacewar (480)》创意工坊物品并设置 `1000×1` 尺寸与空白标题。
- **全自动配置并保存 Steam 展柜（v0.2.0 新增）**：上传完成后自动打开 Steam 个人资料展柜编辑页，自动寻找空闲槽位（或已有同类展柜槽位），依次填入作品 ID 并点击保存，无需手动去网页里一个个挑选！
- **自动适配系统代理**：自动读取 Windows 系统代理设置，确保 Steam Cloud 上传在国内代理/加速器环境下稳定直通。
- **纯 Rust 单文件二进制**：内置深色 Steam 风格本地 Web UI（支持拖拽多图、队列进度、实时日志、直达作品链接与展柜设置页），零外部运行时依赖。

## 🚀 快速开始

> **提示**：使用前请确保网络可以正常访问 Steam 社区（国内用户请先开启加速器加速 Steam 社区）。

### 方式一：直接下载可执行程序（推荐）

前往本仓库的 [Releases 页面](https://github.com/Satono-Diamond/steam-showcase-uploader/releases/latest) 下载 `steam-showcase-uploader.exe`，双击运行即可（无需安装 Rust 或任何运行库）。

### 方式二：从源码编译运行

需要安装 Rust 工具链（1.75+）：

```bash
git clone https://github.com/Satono-Diamond/steam-showcase-uploader.git
cd steam-showcase-uploader
cargo run --release
```

程序启动后会自动在浏览器打开本地控制台（`http://127.0.0.1:<随机端口>`）。

### 方式三：命令行参数

```bash
# 指定本地控制台端口
steam-showcase-uploader --port 18080

# 手动指定 Chrome / Edge 路径（也可以在程序同级 data/browser.txt 中写入路径）
steam-showcase-uploader --browser "C:\Program Files\Google\Chrome\Application\chrome.exe"

# 仅启动本地服务，不自动打开浏览器
steam-showcase-uploader --no-open
```

## 📖 使用步骤

1. 运行 `steam-showcase-uploader`，在自动打开的控制台页面点击 **「1. 打开浏览器登录 Steam」**。
2. 在弹出的隔离浏览器窗口中登录你的 Steam 账号（等待聊天页加载完成，右上角状态变为「已登录 Steam」）。
3. 选择展柜模式（艺术作品 / 截图 / 创意工坊），拖入一张或多张准备好的 GIF / PNG / JPG 图片。
4. 点击 **「2. 开始一键上传」**，等待队列完成即可点击「查看作品 ↗」或前往 [Steam 展柜设置页](https://steamcommunity.com/my/edit/showcases) 装饰你的个人资料！

## 🔒 隐私与安全说明

- 本项目仅与本地 `127.0.0.1` 及 Steam 官方域名（`steamcommunity.com` 及其返回的图片上传 CDN）通信。
- 隔离浏览器配置存放在程序同级 `data/browser-profile/` 目录，不读取你日常浏览器的 Cookie 或扩展。
- 所有核心逻辑（包括注入脚本 `assets/bridge.js` 与图像补丁 `src/image_patch.rs`）完全开源，欢迎审计。

## 📄 License

[MIT](./LICENSE)
