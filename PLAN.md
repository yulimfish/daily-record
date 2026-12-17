# Daily record Implementation Plan

## Current status — 2026-12-17

Use only Q66CN 4.100.179, isolated Mirage storage and synthetic audio. See [current evidence](q66-test/q66cn-179/RESULT.md) and [handoff](HANDOFF.md). Older sections record earlier milestones.

- [x] Review the core, watch and AstroBox code and test the recording, recovery and transfer fixes. The earlier `23f317b` baseline passed core (52), watch (118) and plugin (77) host tests.
- [x] Preserve the checkpoint when both audio paths disappear after recording data. On Mirage, verify the warning, absence of a fabricated End and ability to record manually after reboot.
- [x] Require a verified per-segment reclaim receipt before deleting the WAV. Exercise missing middle and final WAVs, restored sync, legitimate reclaim and reboot on Mirage with AstroBox-NG.
- [x] Replay the fourth-round watch candidate on Mirage. Read back seven production sessions after nine checks. Verify 89 WAVs and 90 index records in the separate screen-off probe.
- [x] Handle v4 JSON timer events, ignore stale callbacks and preserve HELLO bindings after loss. Verify dropped CAPS and 35 retained segments with separate instrumented and unmodified plugins.
- [x] Repeat two-session sync, reload and explicit reclaim with the final plugin. Use a separate UI fixture to exercise Auto-Sync through the real v4 timeout. Recheck the 32-segment corrupt tail and zero-time export.
- [x] Verify `Time missing` after failed metadata writes and restart. Compare the original, persisted and exported WAV despite the host rejecting a zero timestamp. Give low space priority.
- [x] Check the tail of a full 32-segment snapshot before returning the first page. Reproduce silent cleanup of a damaged End on Mirage and cover unindexed active audio in a host regression.
- [x] Repeat with `23f317b` on Mirage. Confirm LIST error 8 preserves all 66 archive files with AutoFree on. Sync 35 valid segments across batches and verify 72 unchanged archive files with AutoFree off.
- [x] Verify that a corrupt archive blocks a two-session sync, then restore the saved End and timestamps on a clone and compare both recordings after host reload.
- [x] Preserve contiguous index records after interrupted cleanup. Reject ambiguous session IDs and failed timestamp reads before publishing a watch snapshot.
- [x] Reject duplicate object IDs across LIST pages before starting a transfer. Retry on the same transport after the invalid list is corrected.
- [x] Reproduce and fix conflicting recovery files, unindexed active WAVs, expired grants on a bound transport and an incomplete inventory after directory sync retry.
- [x] Exercise manual recording, archive rotation, preferences, corrupt startup files and denial of export in the production module on Mirage. Test low space and injected sleep/wake separately with probes.
- [x] Verify conflicting WAV preservation and recording interruption across emulator restart. Fix the stale recovery subtitle and compare all four manual retry outcomes on Mirage.
- [x] Verify a synthetic test peer with the real AstroBox-NG plugin host, including persisted WAV digests, reload and explicit reclamation. Keep production export denied while the peer identity cannot be verified.
- [x] Test an empty archive with an interrupted cleanup prefix and duplicate archived sessions on Mirage. Confirm the host reports LIST error 8 and both copies survive with AutoFree enabled.
- [ ] Verify authenticated production transfer and the native save dialog once their prerequisites are available.
- [ ] Establish hardware evidence for microphone release, thermal behavior, power use, interrupted writes and wireless reliability before recommending deployment.

## Historical status — 2026-12-12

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
| UI（Aeris UI） | 完成并 Mirage 验收 | `daily_record/src/ui.rs` + `config.rs`；`.ko` 149,336 B；`q66-test/q66cn-179/ui/screenshots/` 与 `q66-test/q66cn-179/antibrick/` 含完整 212×520 界面截图。2026-12-16 升级：新增持久化 `config.bin`（`DRC1`+CRC32）、全天候主动启停按钮（睡眠暂停期间亦可正常停止）、`HH:MM:SS` 时长格式、以及三大开关（`Export`、`Sleep[Exp]` 实验性默认关闭、`AutoFree` 传完即删默认开启）；修复 `state_label` `"State: Recovered"` 换行截断。依赖 `build/Aeris-UI`（`third_party/aeris-ui.rev` + `third_party/fetch-aeris-ui.sh`）。 |
| 传输与导出 | 两阶段传完即删、多会话时间戳与 Mirage 端到端实测全部通过 | 手表端 `FsBackend` + 导出同意门控 + 传完即删（`auto_reclaim`）：突破 `MAX_SNAPSHOT_ENTRIES` 32 段限制（跳过已回收 WAV 分批扫描）、`commit` 验证后立即删除 `<seq>.wav` 并清理空归档槽、多会话防断电轮转（`rot.tmp` + `a<slot>_*`，修复二次录音 `SessionMismatch`）、`seg_times.bin` 原子写（修复 Canopus `O_TRUNC` 截断与 `seg_times.tmp` 清理）及真实 `PIPELINE.buffer_usage()` 背压上报。手机端 `astrobox/src/{persist,sync,transfer,ui}.rs`：严格实现「先验签落盘 `/data/persist` → 再发 `COMMIT` 触发手表删原件」两阶段提交、修复 `transfer_id`/单调 `request` 绑定以支持 >32 段多批同步与 `Auto-Sync` 自动轮询、支持 UTC/相对时间戳显示与导出文件命名。2026-12-16 实测：`q66-test/q66cn-179/sync_reclaim/` 基于未修改正式 `daily_record.ko` + `AstroBox-NG` `pluginsystem` + `daily-record.abp`（179,352 B）经真实 RFCOMM+CanopusConnect 完成 2 会话 3 段同步落盘 `/data/persist/`、重载回显 `Downloaded Segments (3)` 与 `Export Stitched WAV (3 segs)`，手表 NAND 实证 `remaining_wavs=[]` / `remaining_arch_idxs=[]` 传完即删。 |
| 睡眠检测、长时熄屏与防变砖 | 16 分钟熄屏、低空间、uORB 睡眠及正式 `.ko` 防变砖混沌全部验收 | `daily_record/src/sleep.rs` + `lib.rs` 自动暂停钩子已接入 `Sleep[Exp]` 实验开关与 `config.bin`。2026-12-16：1) 修复 Canopus FS v1 `readdir` EOF 返回码写反（`0`=条目、`>0`=EOF）导致的真实固件 UI 线程死循环重大防变砖隐患；2) `q66-test/q66cn-179/antibrick/` 基于未修改正式 `daily_record.ko` 全部 5 步实测通过（UI 截图、2 段 `seg_times.bin` 精确 8,190 ms 间隔、二次录音归档轮转零 `SessionMismatch`、`config.bin` 跨重启持久化、植入损坏 `config.bin`/`session.bin`/`open.tmp`/`idx_99.tmp` 后重启激活零崩溃且自愈）；3) 主机测试 `daily-record-core` 48/48、`daily_record` 76/76、`astrobox` 64/64 及 ARM `thumbv8m --features device` 零告警全部通过。 |

### 未完成 / 待办
1. AstroBox-NG 桌面窗口内 GUI 人工点击验收（触发 `Export Stitched WAV` 原生 `NSSavePanel` 保存弹窗并校验导出文件）；
2. `UnverifiedBackend` 路径仍 fail-closed，正式双向身份认证与信道加密证明待上游 `CanopusConnect` 契约落地；
3. 真机物理硬件验证（真实 BES2700 麦克风波形/功耗/发热、真实睡眠传感器触发、真机物理掉电）。
