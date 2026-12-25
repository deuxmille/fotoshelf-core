<div align="center">
  <img src="docs/app-icon.png" alt="FotoShelf" width="76" />
  <h1>fotoshelf-core</h1>
  <p><strong>Pure-Rust, zero-network, copy-only photo &amp; video organizer engine powering FotoShelf.</strong></p>
  <p>
    <strong>English</strong> &nbsp;|&nbsp; <a href="README.zh-CN.md"><strong>简体中文</strong></a>
  </p>
  <p>
    <a href="https://github.com/deuxmille/fotoshelf-core/actions/workflows/ci.yml"><img src="https://github.com/deuxmille/fotoshelf-core/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-248a3d.svg" alt="MIT License" /></a>
    <img src="https://img.shields.io/badge/Rust-2021-b25000.svg" alt="Rust 2021" />
    <a href="https://fotoshelf.com"><img src="https://img.shields.io/badge/Website-fotoshelf.com-0071e3.svg" alt="Website" /></a>
    <a href="https://afdian.com/a/deuxmille"><img src="https://img.shields.io/badge/Afdian_%E7%88%B1%E5%8F%91%E7%94%B5-deuxmille-946ce6.svg" alt="Afdian" /></a>
  </p>
  <p>
    <a href="https://dl.fotoshelf.com/FotoShelf_0.9.9_x64-setup.exe"><strong>Download Free Windows GUI (v0.9.9)</strong></a>
    &nbsp;&middot;&nbsp;
    <a href="https://fotoshelf.com"><strong>Official Website</strong></a>
    &nbsp;&middot;&nbsp;
    <a href="https://fotoshelf.com/faq.html"><strong>FAQ &amp; Privacy</strong></a>
  </p>
</div>

---

## Official Desktop GUI

`fotoshelf-core` is the open-source MIT Rust library and CLI engine. Prefer a point-and-click desktop app? The official **[FotoShelf Windows GUI](https://fotoshelf.com)** compiles this exact crate directly — and its **Local Folder Organizer** tab is **free forever with unlimited files** (no account, zero ads, no card required).

[![FotoShelf Local Folder Organizer GUI (Free Forever)](docs/gui-organize-en.png)](https://fotoshelf.com)

<p align="center"><sub><em>FotoShelf Desktop — Local Folder Organizer tab (powered by <code>fotoshelf-core</code>, free forever for PC folders, camera SD cards &amp; Android exports).</em></sub></p>

<details>
<summary>Preview: iPhone USB/Wi-Fi + iCloud Dual-Source Backup Tab (Free 100-item trial built into the same installer)</summary>
<br />

[![FotoShelf iPhone & iCloud Backup GUI](docs/gui-backup-en.png)](https://fotoshelf.com)

<p align="center"><sub><em>Optional iPhone USB/Wi-Fi + iCloud dual-source backup tab — includes free real-library health scan and 100-item trial backup.</em></sub></p>
</details>

---

## Edition Comparison

| Edition | Interface &amp; Scope | Offline Photo Organizer (`fotoshelf-core`) | iPhone USB/Wi-Fi + iCloud Merge | Price |
| :--- | :--- | :--- | :--- | :--- |
| **`fotoshelf-core` (This Repo)** | Open-source MIT Rust library + CLI | Unlimited (SHA-256 dedup, EXIF/QuickTime dates, 29,078 offline cities, hardlink views) | Not included | **MIT Free** |
| **[FotoShelf Desktop Free](https://fotoshelf.com)** | Native Windows 10/11 GUI (`27.3 MB`) | **Unlimited forever** (uses this exact MIT crate) | Free real-library health scan + **100-item trial backup** | **$0 Forever** |
| **[FotoShelf Pro Lifetime](https://fotoshelf.com/#pricing)** | Native Windows 10/11 GUI (2 PCs, offline after 1-time key check) | **Unlimited forever** | **Unlimited** iPhone USB/Wi-Fi + iCloud (`.com` &amp; `.cn`) merge + album hardlinks | **$9.9** (¥29 Early Access / $19 regular) |

---

## Key Capabilities

- **Strictly Copy-Only Safety**: Never deletes or edits user source directories. Atomic destination writes stage `.tmp` files and rename only after verified completion.
- **Byte-Level SHA-256 Deduplication**: Persistent `.fotoshelf_hash_cache.json` plus content hashing prevents duplicate copies even across renamed files.
- **True Capture Timestamps**: Extracts EXIF `DateTimeOriginal` / `CreateDate` (`JPEG`, `HEIC`, `PNG`, `RAW`) and QuickTime `mvhd` / `com.apple.quicktime.creationdate` UTC metadata with local timezone conversion (`.mov`, `.mp4`, `.m4v`, `.3gp`), accurately restoring capture mtimes.
- **29,078 Offline Cities (`data/geopack.shgp`)**: Spatial polygon and grid reverse geocoding built from GeoNames (`CC-BY-4.0`), Natural Earth (Public Domain), and Unicode CLDR across 7 languages (`en`, `zh`, `ja`, `ko`, `fr`, `de`, `es`) with **zero online map or geocoding API calls**.
- **Zero-Space Hardlink Views (NTFS / APFS)**: Organizes canonical originals under `Photos/YYYY/YYYY-MM/` (or `YYYY-MM-DD`) and `Videos/`, then attaches `By_Location/` hard links via `std::fs::hard_link` without consuming double disk space.

---

## Quick Start (CLI)

Requires Rust (`stable` toolchain via [rustup](https://rustup.rs/)). After fetching dependencies once, builds and runs completely offline:

```bash
git clone https://github.com/deuxmille/fotoshelf-core.git
cd fotoshelf-core

# Inspect embedded 29,078-city GeoPack metadata
cargo run --release --bin fotoshelf -- geopack

# Scan a messy folder or camera SD card (read-only preview)
cargo run --release --bin fotoshelf -- scan "D:/Camera_SD_Backup"

# Preview organization + offline city hardlink views without writing files
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/Photo_Library" --dry-run --location --en

# Execute copy-only organization (source directory stays 100% untouched)
cargo run --release --bin fotoshelf -- organize "D:/Camera_SD_Backup" "D:/Photo_Library" --location --en
```

---

## Rust Library Usage

```rust
use fotoshelf_core::organizer::{self, OrganizeOptions};
use std::collections::HashMap;
use std::path::Path;

fn main() -> Result<(), String> {
    let opts = OrganizeOptions {
        prefer_zh: false,
        group_by_location: true,
        hardlink_from_source: false,
        ..OrganizeOptions::default()
    };

    let result = organizer::organize_with_options(
        Path::new("D:/Camera_SD_Backup"),
        Path::new("D:/Photo_Library"),
        &opts,
        &HashMap::new(),
        |done, total, name| println!("[{done}/{total}] {name}"),
    )?;

    println!("Archived {} photos, {} videos ({} city hardlinks)", result.new_photos, result.new_videos, result.location_links);
    Ok(())
}
```

---

## Security & Zero-Network Audit Guide

Reviewers can independently verify every safety guarantee in seconds:

1. **Zero Network Crates by Default**:
   ```bash
   cargo tree --edges normal
   ```
   With `default = []`, `fotoshelf-core` compiles **zero** HTTP, TLS, or async runtime crates (`reqwest` is isolated behind the opt-in `online-geopack` feature, disabled by default).
2. **Strictly Scoped `fs::remove_*` Calls**:
   Every `fs::remove_file`, `fs::remove_dir`, or `fs::remove_dir_all` inside `src/organizer.rs` operates strictly inside the **destination archive** (cleaning aborted `.tmp` partial copies and atomically swapping temporary `By_Location/` rebuild folders or legacy cache files). Both the CLI (`hardlink_from_source: false`) and the desktop Local Folder Organizer treat user source directories as strictly read-only.
3. **Public Ed25519 Key in `src/geopack.rs`**:
   `GEOPACK_PUBLIC_KEY_HEX` is a public verification key used strictly to verify signatures on optional updated `.shgp` packs; no private key exists anywhere in this repository.

---

## Open-Core Architecture Boundary

To sustain long-term development without ads, telemetry, or forced subscriptions, FotoShelf uses a strict Open-Core split:

- **Open Source (MIT — `fotoshelf-core`)**: Core copy-only archive engine, EXIF/QuickTime metadata parser, SHA-256 deduplicator, embedded GeoPack offline geocoder, NTFS/APFS hardlink builder, and CLI.
- **Commercial Desktop App ([`fotoshelf.com`](https://fotoshelf.com))**: Depends directly on `fotoshelf-core` and adds Windows Apple driver recovery, native iPhone `Photos.sqlite` + AFC USB/Wi-Fi streaming, Global &amp; China Mainland iCloud dual-source merge, the Tauri v2 desktop GUI, and offline Ed25519 `FS2` machine licensing.

---

## License & Open-Data Attribution

- Rust source code: **[MIT License](LICENSE)** (`Copyright (c) 2026 deuxmille / FotoShelf`).
- Embedded GeoPack open-data attribution (`GeoNames CC-BY-4.0`, `Natural Earth Public Domain`, `Unicode CLDR`): see **[NOTICE](NOTICE)**.

---

## More Open-Source Projects by `deuxmille`

- **[`grepos`](https://github.com/deuxmille/grepos)** *(Node.js, MIT)* — Zero-server `.mailbox/` workflow CLI, native Antigravity hooks, Sidecar auto-wakeup, and `ProgressGate` for multi-repo Gemini Desktop + Antigravity orchestration.
- **[`gdrive-research-hub`](https://github.com/deuxmille/gdrive-research-hub)** *(Python, MIT)* — Zero-API-cost personal research hub curating local PKM & multi-source intel into lossless Google Docs + media for Gemini App & NotebookLM.

<!-- AFDIAN_SUPPORT:START:en -->
---

## Support & Creator (爱发电)

[![Afdian 爱发电](https://img.shields.io/badge/Afdian_%E7%88%B1%E5%8F%91%E7%94%B5-deuxmille-946ce6?style=for-the-badge)](https://afdian.com/a/deuxmille)

If you find this project helpful, you can support ongoing development ("buy me some token") via **Afdian (爱发电 · WeChat Pay / Alipay)**:

- **Afdian Creator Page (爱发电创作者主页)**: [https://afdian.com/a/deuxmille](https://afdian.com/a/deuxmille)
- **FotoShelf Official Website**: [https://fotoshelf.com](https://fotoshelf.com) · [中文官网](https://fotoshelf.com/zh/)
<!-- AFDIAN_SUPPORT:END:en -->
