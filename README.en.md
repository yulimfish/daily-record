# Daily Record (全天候记)

[简体中文](README.md) | **English**

An all-day voice recorder **Canopus** native module and **AstroBox NG** companion plugin for Xiaomi Smart Band 11 (Q66CN `4.100.179` / BES1503).

> [!NOTE]
> Verified end-to-end across multiple rounds on the **Mirage Q66CN `4.100.179` isolated emulator** and **AstroBox-NG host (isolated synthetic peer)**, including anti-brick crash recovery tests. Physical hardware validation (power/thermals, real power loss, wireless throughput) and upstream mutual peer authentication are still in progress.

---

## Screenshots (Mirage Q66CN `4.100.179`)

### Home & Recording States
| Home (Idle) | Recording | Menu (Jump Cards) |
| :---: | :---: | :---: |
| ![Home Idle](docs/images/en-home-idle.png) | ![Recording](docs/images/en-home-recording.png) | ![Menu Jump Cards](docs/images/en-home-scrolled.png) |

### Sub-Pages (Native Edge Swipe-Back)
| Sync Settings | Segments (Checkbox) | Delete Dialog | Advanced | About |
| :---: | :---: | :---: | :---: | :---: |
| ![Sync Settings](docs/images/en-sync.png) | ![Segments](docs/images/en-segments.png) | ![Delete Dialog](docs/images/en-segments-dialog.png) | ![Advanced](docs/images/en-advanced.png) | ![About](docs/images/en-about.png) |

---

## Key Features

- **All-Day Segmented Capture & Crash-Safe Storage**
  - Supports four quality presets with live remaining recording duration estimation (accounting for OTA reserve space):
    - **High 16 kHz** (mono 16-bit PCM, `32,000 B/s`, default)
    - **Long 16 kHz** (2-bit block-adaptive ADPCM `0x5A32`, `4,250 B/s`, preserves 16 kHz bandwidth, ~4.1 hours per 60 MB; transparently decoded to standard 16 kHz PCM16 WAV on AstroBox export)
    - **Standard 8 kHz** (mono 16-bit PCM, `16,000 B/s`, 2x storage duration)
    - **Long 8 kHz** (2-bit block-adaptive ADPCM `0x5A32`, `2,125 B/s`, ~8.2 hours per 60 MB; transparently decoded to standard 8 kHz PCM16 WAV on AstroBox export)
  - Seals segments frequently at `256 KiB` (including 44 B WAV header) to minimize data loss on sudden power-off; supports multi-session archive rotation (`a<slot>_*`) and persistent wall-clock timestamps (`seg_times.bin`).
  - Background stability hardening: `32 KiB` SPSC ring buffer with soft overrun recovery and `10 s` checkpoint intervals to minimize NOR Flash wear and stalls.
- **Segment Management & Deletion**
  - Located in the **Segments** sub-page using Aeris-UI `Checkbox` cards; selecting items reveals a fixed red `Bottom` delete button and an Aeris-UI `Dialog` confirmation (dismissing keeps selections; exiting the sub-page clears them). Writes `DRR1` reclaim proofs before unlinking WAVs.
- **Firmware Update Space Reservation (Enabled by Default)**
  - Queries live `/data` free space and reserves space for OTA firmware updates by default: calculated from Q66 `vela_ap.bin × 2.5` aligned to the device's `/data` block size and total capacity (`29.3 MB` on Q66's 128 MiB `/data`, falling back to `8.0 MB` when toggled off), with low-space warnings and graceful stop/seal before exhaustion.
- **Crash Recovery & Anti-Brick Self-Healing**
  - Persists `DRS1` checkpoints and `DRI2` SHA-256 hash-chain indices; automatically recovers verified PCM tails after unexpected reboots.
  - Quarantines corrupt `config.bin`, `session.bin`, `open.tmp`, or malformed indices on boot without blocking new recordings.
- **Sleep Auto-Pause (Experimental)**
  - Located in the **Advanced** sub-page; pauses capture automatically while the firmware reports sleeping and resumes in the same session on wake (off by default).
- **Two-Phase Verified Sync & Auto-Free (Enabled by Default)**
  - Located in **Sync Settings** with both **Export** and **AutoFree** enabled by default; the AstroBox NG v4 plugin (synced with AstroBox's zh-Hans / zh-Hant / en language) verifies hashes and commits atomically to `/data/persist` before sending `COMMIT` to the band, supporting >32-segment batched sync, oldest-first resume, and full WAV export.
  - When **AutoFree** is enabled, each reclamation writes and verifies a `DRR1` proof before deleting the source segment.
  - Production builds stay **fail-closed** until an upstream verifiable peer identity & encryption contract is available.
- **Aeris-UI Band 11 Design & System-Synced `i18n`**
  - Built with Aeris-UI Band 11 conventions: curved ArcClock header with scroll-shrinking title, Jump Card sub-page navigation, curved bottom-edge Record/Stop button, and native edge swipe-back.
  - Built-in **Simplified Chinese**, **Traditional Chinese**, and **English** locales synced automatically with system language settings.

---

## Repository Layout

```text
.
├── src/                    # daily-record-core: segmented recorder, recovery, DRI2 index, protocol
├── tests/                  # Host integration tests for the core crate
├── daily_record/           # Watch Canopus ABI 2 module (capture pipeline, storage, sleep, UI, i18n)
├── astrobox/               # Phone AstroBox NG v4 plugin (WASI wasm32-wasip2, sync & export)
├── astrobox-wit/           # AstroBox v4 WIT interface definitions
├── third_party/            # Aeris-UI fetch script and Band 11 (.179) patches
├── q66-test/               # Mirage Q66CN isolated verification scripts and results
├── .github/workflows/      # GitHub Actions CI for .canopus and .abp packaging
├── DESIGN.md               # Architecture and wire protocol specification
└── PLAN.md / HANDOFF.md    # Development plan and handoff notes
```

---

## Build & CI Packaging

### GitHub Actions (CI)
[.github/workflows/build.yml](.github/workflows/build.yml) runs host unit tests and builds release artifacts on every push to `main` and pull request:
- `daily-record-canopus`: `daily_record-0.1.0.canopus` (Watch module package)
- `daily-record-abp`: `daily-record.abp` (AstroBox NG plugin package)

Pushing a `v*` tag automatically creates a GitHub Release with both packages attached.

### Local Verification Commands
```sh
# 1. Core storage / recovery / protocol tests
cargo test

# 2. Watch module host tests & ARM device check
cd daily_record
cargo test -- --test-threads=1
cargo check --target thumbv8m.main-none-eabi --no-default-features --features device

# 3. AstroBox plugin host tests & .abp packaging
cd astrobox
cargo test
python3 scripts/build_dist.py --release --package
```
