# Daily record Implementation Plan

## Current status — 2026-12-12

Use Q66CN 4.100.179 exclusively for further testing. The original plan below is historical. Use an isolated Mirage library and synthetic data. Keep production capture and sensitive transfer disabled until the platform requirements in DESIGN.md are met.

- [x] Verify host recording, recovery, consent, direct-mic, real `statfs` space-query, capture pipeline, persistent `SegmentIndex`/startup recovery and transfer logic (45 core, 34 device and 44 plugin tests).
- [x] Locate and verify Q66CN 4.100.179 direct firmware mic capture (`nuttx_audio_open/start/stop/close` -> `af_stream_*`, `cfg_aud_input_path_cfg` = `(1, 0x00050007)`) and `statfs("/data")` (`0x0C33_DB01`, LittleFS `f_bsize=131072`, 128 MiB partition, 997 blocks free) inside this repo (`daily_record/src/{mic,fs_space,capture_pipeline,storage,heap}.rs`, `q66-test/q66cn-179/{mic,statfs}`).
- [x] Wire `CapturePipeline`, startup `recover_pcm`, and `SegmentIndex` into `daily_record` lifecycle and verify full `daily_record.ko` (55,472 B) build + CPC2 install + activation (`state:13`) on Mirage `.179`.
- [x] Install and activate Daily record through CPC2 on Mirage (`12934fc`).
- [x] Verify short background timer writes across a dark screen and wake (`8070ac6`). The broader service gate still reports two unexpected skips.
- [x] Check four full synthetic WAV segments using an independent C probe (`d13bdca`).
- [x] Exercise the Rust `Recorder` against Canopus storage, including a partial final segment and independent readback (`q66-test/q66cn-179/recorder`).
- [x] Exercise `daily_record_core::recovery::recover_pcm` across a real Mirage `.179` reboot (Boot 1 records `1.wav`, unsealed `open.tmp` with odd trailing byte, and SHA-256-checked `prefix.bin`; Boot 2 reloads Supervisor, reads `prefix.bin`, recovers `2.wav` via SHA-256 readback, verifies idempotent repeat recovery and corrupt-destination rejection; `q66-test/q66cn-179/recovery`). Real abrupt mid-write power-loss remains unproven.
- [x] Add simulated BES CODEC RX mic (`bes_codec` @ `0x40300000` -> `DMA0` req 0) to Mirage `qemu-miwear` (`d1f71f2eb2`) / `Mirage` (`8721f9b`) under `Yulimfish` identity; verified live 640 B / 20 ms DMA callbacks (`cb_count=21`, `cb_bytes=13440`).
- [x] Verify end-to-end live simulated-mic capture + 256 KiB sealing + `SegmentIndex` + abrupt `SIGKILL` power-loss recovery in Mirage `.179` (`q66-test/q66cn-179/e2e`): 6 full WAVs + recovered `7.wav` = 816,640 continuous lossless frames, 8 `DRI2` index records, `statfs` 125,184 KiB free.
- [ ] Verify authenticated plugin transfer, durable receipts and export (pending upstream peer attestation & AstroBox storage contract). UI work still awaits approval.

See [the .179 results](q66-test/q66cn-179/RESULT.md) for evidence and limitations.

## Original planning notes (superseded where they conflict with current status)

**Goal:** Implement the reviewed Daily record design within this directory, preserving fail-closed platform boundaries.

**Architecture:** Separate host-testable recording/storage and protocol logic from the Canopus and AstroBox adapters. Synthetic data and simulated authentication are confined to tests.

**Tech Stack:** Rust, Canopus ABI 2, AstroBox API level 4, wasm32-wasip2.

**Spec:** `DESIGN.md`.

## Constraints

- Target only Q66CN 4.100.139. Do not modify reference repositories, firmware, or existing images; do not use real devices or personal audio.
- No real recording without a supported capture interface and background guarantee. No sensitive transfer without verified peer identity, routing, encryption and storage guarantees.
- Do not publish, stage or commit. UI changes await appropriate approval. Independent audit is assigned externally.

## Checkpoints

- [ ] Build testable protocol framing and canonical control data, verify six fixed vectors, malformed frames and both endpoint implementations.
- [ ] Implement session and segmented storage with bounded writes, recoverable metadata, fault injection and synthetic continuity tests.
- [ ] Implement fail-closed authorization and transfer state machines, resumable reception, safe export and failure retention tests.
- [ ] Build real ABI 2 Canopus module and AstroBox v4 plugin, package both and run targeted host tests.
- [ ] Attempt only officially supported isolated CN simulator module verification; record actual results and limitations, stop any processes started.

Review focus: old callbacks after cancellation; corrupt or partial files; replay across connection generations; no disclosure when peer verification is missing; atomic publication and preservation of unrelated data.

## Current checkpoint

- `cargo test --offline`: 9 host tests passed; only wire framing, partial session state and a fail-closed probe handler are covered. The six documented samples were checked in one implementation, not across two endpoints.
- `build/canopus-cli/debug/canopus` built using project-local Cargo cache. Isolated Rust toolchain includes `thumbv8m.main-none-eabi`; `rustup toolchain install` reported a post-install error because rustup itself is outside the isolated Cargo home, although `rustup target list --installed --toolchain stable` confirmed the target.
- `daily_record/build/xiaomi-band-11-4.100.139/daily_record.elf` is a verified *unmodified template scaffold*, not the Daily record implementation; its lifecycle and functionality do not yet satisfy the spec. It must not be treated as a usable module.
- `build/astrobox/wasm32-wasip2/release/astrobox_plugin_daily_record.wasm` is a compiled v4 adapter scaffold with no product functionality, not a packaged plugin.
- `scripts/emu/band11_smoke.py` supports .155/.179 TC only and does not support CN .139. It also builds and writes reference paths, contrary to this task's boundary. Do not run it as a CN test.
- At that earlier checkpoint, no synthetic recording or recovery test had been performed. See the recording checkpoint below for later evidence; actual capture, authorized transfer, cross-endpoint interoperability, export, module loading and UI remain unverified.

## Recording and recovery work

Scope: `src/session.rs`, new storage module and corresponding host tests only. The owner of the device module must provide the actual Canopus filesystem and capture adapters; this work cannot claim platform durability.

Latest direction overrides the original five-minute recommendation: no duration-based session limit; use a configurable sealed-file byte budget, provisionally 64 KiB including the 44-byte WAV header, round down at PCM frame boundaries, and reserve additional close/metadata space. Keep original recordings by default; sync early only after valid authorization and durable-copy guarantees, and retry oldest first when reconnected. UI decisions are not confirmed.

1. Test and implement bounded PCM segmentation, stable frame sequence, stop/drain, and rejection of stale callbacks.
2. Test and implement explicit filesystem abstraction, short-write accounting, capacity reservation and fail-closed error handling.
3. Test and implement segment sealing, checksum metadata and restart recovery with fault injection and retention of prior committed files.
4. Run isolated host tests and report exactly which durability and integration requirements remain unproven. No commits; independent audit is delegated by the coordinator.

### Recording checkpoint

- `src/recording.rs`: PCM segmentation and short-write accounting over `Sink`, plus a byte-bounded callback-copy queue that drains on stop and retains already accepted data on overflow. `Recorder::with_byte_budget` takes the total-file budget, per-frame bytes, container overhead and reserve. The adapter must serialize calls, close capture before stop, and provide real capacity, exclusive files and durable seal. `persisted_frames` advances only after `seal` returns success.
- `src/recovery.rs`: known, verified raw PCM prefix to a separate WAV, short writes, SHA-256 readback, repeat recovery against an existing verified matching output, and preserved source. Caller must prove no writer exists and provide a durably verified source prefix; file length alone is not proof.
- `src/journal.rs`: checksummed two-generation internal journal, segment length/hash verification, frame/gap validation, readback and identified-orphan adoption. The internal journal is not the v1 CBOR export manifest; the backend must provide durable writes, exclusive session scope, segment enumeration and validated WAV headers.
- `src/session.rs`: distinguishes received from persisted frames, requires drain before normal close, and reports unpersisted frames on interruption. Capture closure remains a platform adapter responsibility.
- Tests cover 16 minutes of synthetic 16 kHz PCM using 64 KiB total-file budgets, short writes, simulated interrupted journal commit, capacity rejection, verified recovery retry and real host files. The in-memory integration adapter is test-only, not a Canopus backend. Host file tests do not prove power-loss durability on the watch.
- Remaining before marking the design checkpoint complete: production storage/capture adapter, proven durable prefixes and capacity, pre-opening the next segment, automatic orphan enumeration and format validation, full crash-point/repeated recovery matrix, v1 CBOR export manifest, target device integration and independent audit. Commit remains unauthorized and absent.
- `src/segment_index.rs` adds a separate hash-chained, append-only record index; scanning emits records oldest first with bounded per-record memory and detects holes. Tests exercise 5000 segments and a publish interruption. The old double-slot full-session journal is still capped at 4096 entries and **must not** be used as the long-session index. The new index is not yet wired to a device backend, cannot yet represent gaps/end reasons, and its durability depends on the backend contract. No source deletion or automatic reclamation is implemented.
- Verification: isolated `cargo test --offline` passed 37 tests, including 16 minutes / 470 64-KiB-budget synthetic segments, a 5000-segment accumulated backlog, full-file recovery and fault cases; isolated `cargo check --offline --target thumbv8m.main-none-eabi` passed. These prove host/core behavior, not capture, pairing, a physical power cut, or a persistent Canopus filesystem.

## 进度记录 2026-12-13（三路并行合并后）

已合并入 main（`track/transfer`、`track/ui`、`track/sleep`），host 测试 `daily_record` 39/39，thumbv8m `--features device` 交叉检查通过。

| 路线 | 状态 | 说明 |
| --- | --- | --- |
| UI（Aeris UI） | 完成并 Mirage 验收 | `daily_record/src/ui.rs`；`.ko` 89,780 B；`q66-test/q66cn-179/ui/screenshots/` 含启动器、`Record` 点击后状态更新。依赖 `build/Aeris-UI`（上游 rev 见 `third_party/aeris-ui.rev`，加 `band-11-179` 特性的补丁见 `third_party/aeris-ui-band-11-179.patch`），`daily_record/Cargo.toml` 已改为相对路径 `../build/Aeris-UI/crates/aeris-ui`，并提供 `third_party/fetch-aeris-ui.sh` 一键复现克隆与打补丁。 |
| 传输与导出 | 除持久化外完成 | 手表端 `FsBackend`+导出同意门控；手机端 `astrobox/src/{persist,sync,view,ui}.rs`，`persist.rs` 为持久化预留 trait，当前仅会话内存实现，待 AstroBox-NG 持久化合并后接入。`.abp` 打包通过。联调：AstroBox.app 无 CLI 且无辅助功能权限，改用同一 Rust `CanopusConnect`+Mirage 桥完成 `HELLO→LIST→SELECT→READ→COMMIT` 并拼出 WAV；**尚未在 AstroBox.app GUI 中实机点过**。 |
| 睡眠检测与长时熄屏 | uORB 注入与低空间均已验收 | `daily_record/src/sleep.rs` + `lib.rs` 自动暂停钩子已合入（`316cfae`）。2026-12-16：1) 修复低空间生产缺陷（`src/recording.rs` 允许 `NoSpace`/`CapacityUnknown` 后 `stop()` 封存已接受尾帧；`capture_pipeline.rs` 在 `poll_drain()` 出错时仅停麦不丢弃 `recorder`，`stop_and_finalize()` 可正常封尾并写 `End` 记录清 `session.bin`；`lib.rs` 按错误类型传 `REASON_NO_SPACE` 并在 `activate()` 触碰 `.init` 确保首次建目录），`q66-test/q66cn-179/lowspace/` 重测通过（`VERIFIED LOWSPACE`，5 段 655,250 帧无损、`end_reason=NO_SPACE`、`finalize_ok=1`、`session.bin_left=0`、`open.tmp_left=0`）；2) 新增 `q66-test/q66cn-179/sleep_inject/`，通过固件 `orb_advertise_multi_queue`（`0x0C46_6421`）/ `orb_publish`（`0x0C3F_1141`）向 `ORB_ID(algo_sleep)`（`0x2CA2_FFD0`）注入 `Sleeping(4)` 与 `Awake(5)`，经真实固件 `topic_algo_sleep_cb`（`0x0C6D_3C22`）→ `0x200C_1C24` 触发 `SleepController` 暂停（80,000 帧正常封尾）与唤醒恢复（65,920 帧），在 Mirage `.179` 验收通过（`VERIFIED SLEEP_INJECT`）。 |

### 未完成 / 待办
1. 长时熄屏：`longrun/` 已扩至 90s 保活并重跑，Boot 2 `/canopus/m.longrun179/` 仍为空（`longrun_done.bin` 缺失），待在 `longrun/src/lib.rs` 增加阶段断点定位 Boot 2 激活后卡点并重测；
2. AstroBox.app GUI 内 Mirage Connect 真实联调；
3. AstroBox-NG 持久化合并后实现 `PersistStore`；
4. `UnverifiedBackend` 路径仍 fail-closed，仅在手表端导出同意开启后才走 `FsBackend`。
