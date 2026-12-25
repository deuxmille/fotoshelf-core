<div align="center">
  <img src="docs/app-icon.png" alt="FotoShelf" width="76" />
  <h1>fotoshelf-core</h1>
  <p><strong>驱动 FotoShelf 的纯 Rust、零联网、只复制照片与视频整理核心引擎（MIT 开源）。</strong></p>
  <p>
    <a href="README.md"><strong>English</strong></a> &nbsp;|&nbsp; <strong>简体中文</strong>
  </p>
  <p>
    <a href="https://github.com/deuxmille/fotoshelf-core/actions/workflows/ci.yml"><img src="https://github.com/deuxmille/fotoshelf-core/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-248a3d.svg" alt="MIT License" /></a>
    <img src="https://img.shields.io/badge/Rust-2021-b25000.svg" alt="Rust 2021" />
    <a href="https://fotoshelf.com/zh/"><img src="https://img.shields.io/badge/%E4%B8%AD%E6%96%87%E5%AE%98%E7%BD%91-fotoshelf.com%2Fzh-0071e3.svg" alt="中文官网" /></a>
    <a href="https://afdian.com/a/deuxmille"><img src="https://img.shields.io/badge/%E7%88%B1%E5%8F%91%E7%94%B5_Afdian-deuxmille-946ce6.svg" alt="爱发电" /></a>
  </p>
  <p>
    <a href="https://dl.fotoshelf.com/FotoShelf_0.9.9_x64-setup.exe"><strong>免费下载 Windows 桌面版 (v0.9.9)</strong></a>
    &nbsp;&middot;&nbsp;
    <a href="https://fotoshelf.com/zh/"><strong>中文官网</strong></a>
    &nbsp;&middot;&nbsp;
    <a href="https://fotoshelf.com/zh/faq.html"><strong>常见问题与隐私说明</strong></a>
  </p>
</div>

---

## 官方桌面端 GUI 预览

`fotoshelf-core` 本身是 **MIT 开源纯 Rust 引擎 + 命令行工具**；如果你更习惯点选操作的桌面界面，**[FotoShelf Windows 桌面端](https://fotoshelf.com/zh/)** 直接同源编入了本仓库——其中的**「本地整理」页签永久免费、不限照片数量**，无需注册、零广告、不用绑卡即可长期使用。

[![FotoShelf 本地整理桌面端界面（永久免费）](docs/gui-organize-zh.png)](https://fotoshelf.com/zh/)

<p align="center"><sub><em>FotoShelf 桌面端 —「本地整理」页签（由 <code>fotoshelf-core</code> 同源驱动；相机 SD 卡、安卓导出或电脑杂乱目录永久免费不限量整理）。</em></sub></p>

<details>
<summary>展开预览：iPhone USB/Wi-Fi + iCloud 双源备份页签（同一个安装包内自带免费 100 项真机实测）</summary>
<br />

[![FotoShelf iPhone 与 iCloud 双源备份界面](docs/gui-backup-zh.png)](https://fotoshelf.com/zh/)

<p align="center"><sub><em>进阶商业功能页签：iPhone 本地原片 + 云上贵州 / 海外 iCloud 自动合流去重备份，免费提供全库体检与 100 项实测。</em></sub></p>
</details>

---

## 版本对比

| 版本 | 形态与适用场景 | 本地照片整理核心 (`fotoshelf-core`) | iPhone USB/Wi-Fi + iCloud 双源合并 | 价格 |
| :--- | :--- | :--- | :--- | :--- |
| **`fotoshelf-core`（本仓库）** | MIT 开源 Rust 库 + CLI 命令行 | 不限量（SHA-256 去重、EXIF/QuickTime 拍摄日期、29,078 离线城市、硬链接视图） | 不含 | **MIT 开源免费** |
| **[FotoShelf 桌面免费版](https://fotoshelf.com/zh/)** | 原生 Windows 10/11 桌面端 GUI（`27.3 MB`） | **永久免费、不限数量**（直接编译本 MIT 开源库） | 免费扫描真机/云端全库总数 + **100 项免费试备** | **¥0 永久免费** |
| **[FotoShelf Pro 终身版](https://fotoshelf.com/zh/#pricing)** | 原生 Windows 10/11 桌面端 GUI（绑定 2 台电脑，激活后本地备份断网可用） | **永久免费、不限数量** | **无限次全量备份** + 手机/云上贵州双源合流去重 + 相簿硬链接 | **早鸟 ¥29**（原价 ¥59 / $9.9） |

---

## 核心能力

- **严格只复制底线**：绝不删除、修改用户源目录。写入目标库全程先写 `.tmp` 临时文件，校验完成后再原子重命名。
- **字节级 SHA-256 去重**：配合 `.fotoshelf_hash_cache.json` 增量缓存，跨目录、不同文件名但内容完全相同的原片只保存 1 份。
- **还原真实拍摄时间**：自动读取照片 EXIF `DateTimeOriginal` / `CreateDate`（`JPEG`、`HEIC`、`PNG`、`RAW`）及视频 QuickTime `mvhd` / `com.apple.quicktime.creationdate` UTC 时间并转换为当地拍摄时区（`.mov`、`.mp4`、`.m4v`、`.3gp`），同步修正文件修改时间。
- **内置 29,078 城纯离线地理包（`data/geopack.shgp`）**：基于 GeoNames（`CC-BY-4.0`）、Natural Earth（公共领域）与 Unicode CLDR 编译，支持 7 国语言（`zh` / `en` / `ja` / `ko` / `fr` / `de` / `es`），**不调用任何在线地图或逆地理编码 API**。
- **NTFS / APFS 零空间硬链接视图**：原片规整保存在 `照片/YYYY/YYYY-MM/`（或 `YYYY-MM-DD`）与 `视频/`，同时通过 `std::fs::hard_link` 挂载 `按地域/` 视图——多文件夹浏览却只占用 **1 份磁盘物理空间**。

---

## CLI 快速上手

本地需安装 Rust 稳定版（[rustup](https://rustup.rs/)）。拉取依赖后全程离线编译运行：

```bash
git clone https://github.com/deuxmille/fotoshelf-core.git
cd fotoshelf-core

# 查看内置 29,078 城离线地理包元信息
cargo run --release --bin fotoshelf -- geopack

# 只读扫描相机卡或电脑杂乱目录（不写任何文件）
cargo run --release --bin fotoshelf -- scan "D:/Camera_SD_Backup"

# 模拟演练：查看整理与离线城市硬链接统计，不写入硬盘
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/照片库" --dry-run --location

# 正式执行只复制整理（源目录 100% 原样保留）
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/照片库" --location
```

---

## Rust 库调用示例

```rust
use fotoshelf_core::organizer::{self, OrganizeOptions};
use std::collections::HashMap;
use std::path::Path;

fn main() -> Result<(), String> {
    let opts = OrganizeOptions {
        prefer_zh: true,
        group_by_location: true,
        hardlink_from_source: false,
        ..OrganizeOptions::default()
    };

    let result = organizer::organize_with_options(
        Path::new("D:/Camera_SD_Backup"),
        Path::new("D:/照片库"),
        &opts,
        &HashMap::new(),
        |done, total, name| println!("[{done}/{total}] {name}"),
    )?;

    println!("已归档 {} 张照片、{} 段视频（挂载 {} 条城市硬链接）", result.new_photos, result.new_videos, result.location_links);
    Ok(())
}
```

---

## 安全与零联网自审计指南

欢迎安全审计与极客开发者直接源码核验：

1. **默认构建零网络依赖**：
   ```bash
   cargo tree --edges normal
   ```
   在默认特性（`default = []`）下，依赖树不含 `reqwest`、`hyper`、`rustls`、`tokio` 等任何 HTTP 或异步联网库（`reqwest` 仅作为可选特性 `online-geopack` 隔离声明，默认关闭）。
2. **`fs::remove_*` 作用域严格隔离**：
   `src/organizer.rs` 中的所有 `fs::remove_file` / `fs::remove_dir` / `fs::remove_dir_all` 均仅作用于**目标输出库**（用于清理中断残留 `.tmp` 临时文件、原子重建 `按地域/` 硬链接目录及清理旧缓存文件）。命令行入口强制锁定 `hardlink_from_source: false`，对用户源目录严格只读。
3. **`src/geopack.rs` 中的公钥用途**：
   `GEOPACK_PUBLIC_KEY_HEX` 仅用于对可选外部升级的 `.shgp` 离线地理包做 Ed25519 签名验证，仓库内不含任何私钥。

---

## Open-Core 架构与开源边界

为了在不投放广告、不采集隐私、不强制按年续费的前提下长期维护软件，FotoShelf 采用清晰透明的 Open-Core 架构：

- **开源部分（MIT — 本仓库 `fotoshelf-core`）**：无损只复制归档引擎、EXIF/QuickTime 元数据解析、SHA-256 去重、29,078 城离线地理包、NTFS/APFS 硬链接视图与 CLI。
- **商业桌面版（[`fotoshelf.com/zh/`](https://fotoshelf.com/zh/)）**：直接引用本开源库作为底层引擎，并额外提供 Windows Apple 驱动恢复、iPhone `Photos.sqlite` + AFC USB/Wi-Fi 无线直连拉取、中国大陆云上贵州（`.com.cn`）与海外 iCloud 双源合流、Tauri v2 桌面 GUI 以及 `FS2` 离线授权模块。

---

## 许可证与开放数据归属

- Rust 源码：**[MIT 许可证](LICENSE)**（`Copyright (c) 2026 deuxmille / FotoShelf`）。
- 内置离线地理包开放数据声明（`GeoNames CC-BY-4.0`、`Natural Earth Public Domain`、`Unicode CLDR`）：详见 **[NOTICE](NOTICE)**。

---

## 作者更多开源项目（`deuxmille`）

- **[`grepos`](https://github.com/deuxmille/grepos)** *（Node.js · MIT）* —— 零服务端 `.mailbox/` 多仓库异步研发工作流 CLI、Antigravity 原生钩子、Sidecar 自动唤醒与 `ProgressGate` 熔断器。
- **[`gdrive-research-hub`](https://github.com/deuxmille/gdrive-research-hub)** *（Python · MIT）* —— 零 API 费个人研究库：将本地 Obsidian/Markdown 笔记与多源情报无损编译为 Google Docs + 原图供 Gemini App 与 NotebookLM 协同研究。

<!-- AFDIAN_SUPPORT:START:zh -->
---

## 支持与创作者主页（爱发电）

[![爱发电 Afdian](https://img.shields.io/badge/%E7%88%B1%E5%8F%91%E7%94%B5_Afdian-deuxmille-946ce6?style=for-the-badge)](https://afdian.com/a/deuxmille)

如果这个开源项目对你有帮助，欢迎通过 **爱发电（微信 / 支付宝）** 支持持续开发：

- **爱发电创作者主页**：[https://afdian.com/a/deuxmille](https://afdian.com/a/deuxmille)
- **FotoShelf 官方网站**：[https://fotoshelf.com/zh/](https://fotoshelf.com/zh/) · [English](https://fotoshelf.com)
<!-- AFDIAN_SUPPORT:END:zh -->
