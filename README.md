# fotoshelf-core

**Pure-Rust, zero-network, copy-only photo & video organizer engine powering [FotoShelf](https://fotoshelf.com).**

`fotoshelf-core` is the exact MIT-licensed Rust library crate (`organizer`, `metadata`, `geo`, `geopack`, `transfer`) and offline GeoPack database compiled directly into the [FotoShelf Windows Desktop App](https://fotoshelf.com/) (`v0.9.9+`).

> **Want a native Windows Desktop GUI — or direct iPhone USB/Wi-Fi + iCloud dual-source backup?**
> - Download **FotoShelf for Windows** at **[https://fotoshelf.com](https://fotoshelf.com)** ([中文官网](https://fotoshelf.com/zh/))
> - The GUI **Local Folder Organizer** powered by this crate is **free forever with unlimited files** (no account, zero ads, no card needed) and also lets you test up to **100 iPhone & iCloud items free** before deciding on the `$9.9` / `¥29` one-time Pro Lifetime upgrade.

---

## Edition Comparison

| Edition | Interface & Scope | Offline Photo Organizer (`fotoshelf-core`) | iPhone USB/Wi-Fi + iCloud Dual-Source Merge | Price |
| :--- | :--- | :--- | :--- | :--- |
| **`fotoshelf-core` (This Repo)** | Open-source MIT Rust library + CLI | Unlimited (SHA-256 dedup, EXIF/QuickTime dates, 29,078 offline cities, hardlink views) | Not included | **MIT Free** |
| **[FotoShelf Desktop Free](https://fotoshelf.com)** | Native Windows 10/11 GUI (`27.3 MB`) | **Unlimited forever** (uses this exact MIT crate) | Free real-library health scan + **100-item trial backup** | **\$0 Forever** |
| **[FotoShelf Pro Lifetime](https://fotoshelf.com/#pricing)** | Native Windows 10/11 GUI (2 PCs, offline after 1-time key check) | **Unlimited forever** | **Unlimited** iPhone USB/Wi-Fi + iCloud (.com & .cn) merge + album hardlinks | **\$9.9 / ¥29 One-Time** (Early Access) |

---

## Key Capabilities

- **Strictly Copy-Only Safety**: Never deletes or edits user source directories. Atomic destination writes use temporary files renamed only after byte-for-byte verification.
- **Byte-Level SHA-256 Deduplication**: Persistent `.fotoshelf_hash_cache.json` + exact content hashing prevents duplicate storage even across renamed files.
- **True Capture Dates**: Extracts EXIF `DateTimeOriginal` / `CreateDate` (JPEG, HEIC, PNG, RAW) and QuickTime `mvhd` / `com.apple.quicktime.creationdate` UTC metadata with local timezone conversion (`.mov`, `.mp4`, `.m4v`, `.3gp`), syncing file modified time accurately.
- **29,078 Offline Cities (`data/geopack.shgp`)**: Spatial polygon + grid lookup built from GeoNames (`CC-BY-4.0`), Natural Earth (Public Domain), and Unicode CLDR across 7 languages (`en`, `zh`, `ja`, `ko`, `fr`, `de`, `es`) — **zero online map or geocoding API calls**.
- **Zero-Space Hardlink Views (NTFS / APFS)**: Organizes canonical files under `Photos/YYYY/YYYY-MM/` (or `YYYY-MM-DD`) and `Videos/`, then attaches `By_Location/` hard links (via `std::fs::hard_link`) without duplicating disk space.

---

## Quick Start (CLI)

Requires Rust (`stable` toolchain via [rustup](https://rustup.rs/)). Builds completely offline after dependency fetch:

```bash
git clone https://github.com/deuxmille/fotoshelf-core.git
cd fotoshelf-core

# Inspect embedded 29,078-city GeoPack metadata
cargo run --release --bin fotoshelf -- geopack

# Scan a messy folder or camera SD card (read-only preview)
cargo run --release --bin fotoshelf -- scan "D:/Camera_SD_Backup"

# Preview organization + offline city links without copying files
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/Photo_Library" --dry-run --location --en

# Execute real copy-only organization (source remains 100% untouched)
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/Photo_Library" --location --en
```

---

## Security & Zero-Network Audit Guide

Skeptical users and security reviewers can verify every claim locally in seconds:

1. **Zero Network Crates by Default**:
   ```bash
   cargo tree --edges normal
   ```
   By default (`default = []`), `fotoshelf-core` depends on **zero** HTTP or async networking crates (`reqwest` is gated behind the opt-in `online-geopack` feature, disabled by default).
2. **Scoped `fs::remove_*` Calls**:
   Every `fs::remove_file` / `fs::remove_dir` / `fs::remove_dir_all` inside `src/organizer.rs` operates exclusively inside the **destination archive** (cleaning aborted `.tmp` partial copy files and atomically swapping temporary `By_Location/` rebuild directories or legacy cache files). The CLI enforces `hardlink_from_source: false` so user source directories are strictly read-only.
3. **Public Ed25519 Key in `src/geopack.rs`**:
   `GEOPACK_PUBLIC_KEY_HEX` is a public verification key used only to verify optional externally downloaded `.shgp` packs; no private signing key exists anywhere in this repository.

---

## Open-Core Architecture Boundary

To fund long-term maintenance without ads, telemetry, or subscriptions, FotoShelf follows a clean Open-Core split:

- **Open Source (MIT — `fotoshelf-core`)**: Core archive engine, metadata parser, SHA-256 deduplicator, GeoPack offline locator, NTFS/APFS hardlink organizer, and CLI.
- **Commercial Desktop Product ([`fotoshelf.com`](https://fotoshelf.com))**: Depends directly on `fotoshelf-core` as its organizer engine and adds Windows Apple Driver recovery, direct iPhone `Photos.sqlite` + AFC USB/Wi-Fi streaming, China Mainland (`.com.cn`) & global iCloud merge, Tauri v2 desktop UI, and offline Ed25519 `FS2` machine licensing.

---

## 中文简介

`fotoshelf-core` 是 **[FotoShelf 桌面版](https://fotoshelf.com/zh/)** 底层正在直接使用的 **MIT 开源纯 Rust 本地整理引擎**（同源编译，非重写简化版）：

- **零联网 / 零上传 / 只复制不删源图**：默认依赖树不含 `reqwest` / `hyper` / `rustls` / `tokio` 等任何网络库（可通过 `cargo tree --edges normal` 验证）。
- **离线 29,078 城地理归档 + NTFS/APFS 硬链接**：内置 `data/geopack.shgp`（GeoNames `CC-BY-4.0` + Natural Earth 公共领域数据），按「年份/月份」「地区/城市」整理同一张原片只占 1 份空间。
- **不想敲命令行？** 直接前往 **[fotoshelf.com/zh/](https://fotoshelf.com/zh/)** 下载 Windows 桌面端——「本地整理」页签永久免费、不限数量、免注册零广告，还能免费试备最多 100 项 iPhone / iCloud 原片。

---

## License & Open-Data Attribution

- Rust source code: **[MIT License](LICENSE)** (`Copyright (c) 2026 deuxmille / FotoShelf`).
- Embedded GeoPack open-data attribution (`GeoNames CC-BY-4.0`, `Natural Earth Public Domain`, `Unicode CLDR`): see **[NOTICE](NOTICE)**.
