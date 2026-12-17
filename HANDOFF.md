# Daily record 项目交接文档（HANDOFF）

## 续做摘要（2026-12-17）

### 磁盘与构建路径

- 2026-12-17 用户已清理外置盘 `/Volumes/Yulimfish`；迁移审查证据后当前可用约 434 GiB（清理时核对为约 449 GiB）。后续大体积构建、Mirage 测试库、镜像、模拟验证副本和临时工作区统一放在外置盘，不要默认写入内置盘的 `/private/tmp`、`$TMPDIR` 或旧 `/tmp/astrobox-ng-target`。
- AstroBox-NG 源码位于 `/Volumes/Yulimfish/Projects/AstroBox-NG`，后续构建使用 `CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/AstroBox-NG/target"`。该仓库已忽略 `/target`；核对时该目录尚未创建。`q66-test/q66cn-179/sync_reclaim/verify_sync_reclaim.py` 默认的 `/tmp/astrobox-ng-target/debug/...` 是旧内置盘路径，迁移构建后需用 `Q66_E2E_BIN` / `--e2e-bin` 指向新二进制，或同步修改默认值。
- 宿主联调程序源码位于 `/private/tmp/astrobox-mirage-e2e`（这是源码目录，不是编译输出，勿直接当缓存删除）。下次编译统一使用 `CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/AstroBox-NG/target" cargo build --manifest-path "/private/tmp/astrobox-mirage-e2e/Cargo.toml"`，产物为 `/Volumes/Yulimfish/Projects/AstroBox-NG/target/debug/astrobox-mirage-e2e`；联调时通过 `Q66_E2E_BIN` 或 `--e2e-bin` 指向该外置盘产物。旧 `/private/tmp/astrobox-ng-target` 仅是内置盘可删构建缓存。
- 此前记录中“外置盘仅剩约 35 MiB”只适用于当次构建（历史条目），不再是当前约束。审查证据目录已整体迁移到外置盘 `/Volumes/Yulimfish/evidence/daily-review.V53aRi`，原内置盘目录已移除；迁移保留了文件和软链接，但少数写死旧绝对路径的软链接在归档中会失效。旧 `/private/tmp/astrobox-ng-target` 等内置盘构建/测试目录仍需按需清理，不能视为已自动迁移。

- 第四轮独立复审对 `289d6a6..9f8610b` 的模拟验证范围给出 PASS，阻断 0、重大 0、轻微 2。已按复审意见修正回收注释和空列表轮的证据说明。测试对应的执行逻辑未改动。真机安全与正式对端认证仍待验证。

- `bf7c13c` 与 `2bfde1a` 的组合已在 .179 合成对端和真实 AstroBox-NG 宿主复测。两会话 3 段共 256,000 帧，重载、显式回收、孤立 WAV 拒绝通过。独立测试包只把点击映射到开启自动同步，宿主定时触发后重载 35 段成功。32 段后的坏 End 被拒绝，缺时间样本的 55,680 帧可重载和导出。本轮 37 份隔离模拟设备记录均确认关机。

- 第四轮已修复非空检查点无音频时的误判，以及无法区分异常缺段和主动回收的问题。回收时用 192 字节带 `DRR1` 的段索引保留原 DRI2 和回收依据。旧版无凭据的缺段会保留原件并报告错误 8，可能需要人工核对。请勿把遗留索引当成清理对象。详见 [专项实测](q66-test/q66cn-179/RESULT.md)。

只测 Q66CN `4.100.179`。按 [当前计划](PLAN.md) 和 [分场景验证结果](q66-test/q66cn-179/RESULT.md) 接续。下方旧版的默认回收、传输权限、测试数及运行中设备信息均已过时。

- 第四轮隔离候选 `r4d` 的正式模块九步通过。关机读回 7 个会话共 669,122 帧，录音中关闭模拟器后恢复 53,270 帧，重启未自动开录。另用同版采集与存储代码运行熄屏探针，模拟计时 960,053 ms，89 份 WAV 共 11,540,800 帧逐帧连续，折算音频 721.3 秒。两台模拟设备均已关机。
- 手环在封段时仍无法保存时间就显示 `Time missing`，重启检查当前会话，低空间提示优先。时间未知时仍保留原音频，插件用相对时间显示。宿主演收要求时间大于零，缺时间样本会触发该断言。手环默认和合成配置各通过 125 项主机测试，ARM 正式模块和七个共用存储的探针检查通过。

- 相对基线 `289d6a6`，默认主机测试从 188 项增至 257 项，核心 52、手环 125、插件 80。另有合成对端配置 125 项和握手相关联合回归 4 项。ARM 目标检查与 WASI 插件打包通过。手环锁文件已跟踪，三个 Mirage 脚本均从 Git 索引导出的源码完成离线依赖解析，仍需本机 Canopus 和 Aeris 依赖。
- AstroBox v4 定时器传入 JSON。插件只消费当前超时编号，忽略迟到、重复及无关事件。首次 HELLO 即保留传输号，收不到 CAPS 时同一插件进程可再次同步。连续丢失四个 CAPS 后，测试程序触发第二次同步并成功重载 35 段。未注入插件的 35 段保留模式也通过。重载插件会清空内存中的绑定。
- `23f317b` 修复了恰好 32 段时跳过尾部检查的问题。旧版在 Mirage 中传完 32 段后清掉了损坏的 End，宿主误报成功。修复后同一输入返回 LIST 错误 8，保留全部 66 个归档文件。另用正常的 35 段跨批同步，重载后 11,200 帧连续，关闭回收时 72 个归档文件均未变化。两会话恢复对照使用注入前备份的索引和时间文件。缺少时间文件时首段起始时间可能为 0。
- 索引清理只在确认无 WAV 后从尾部开始，失败时保留连续前缀。时间文件读取失败时拒绝生成可能变化的清单，保留原时间文件。手环发现不同目录槽共用同一会话号时中止当前快照，插件拒绝跨页重复对象编号。旧版本已经产生的断链或重号仍可能需要手工整理。每次非空快照将额外检查各会话首条索引，历史会话多时应关注耗时。
- `open.tmp` 与同编号 WAV 冲突时单独保留旧 WAV，手动开录时重试检查点恢复。活动目录有未索引的 WAV 时 LIST 返回错误 8，原件保留。授权过期后插件沿用传输编号，重新列举并申请授权。目录同步重试成功后立即恢复录音列表和导出。
- 手环可手动录停、按段封存和切换会话。开录前先检查容量。采样连续 5 秒无进展会停录。麦克风释放未确认时界面提示重启，并阻止下一次轮转。恢复时将无法证明完整的尾部另存，`.pcm` 和 `.bad` 各最多 64 个编号。保留的异常文件可能需要手工恢复。归档读取出错会中止本轮同步，避免将缺失的清单报告为全部完成。
- 默认保留原件。旧版 AutoFree 选择不自动沿用。Canopus Connect v1 缺少可验证的插件身份，正式模块拒绝敏感导出。只在隔离合成对端上验证了真实 AstroBox-NG 宿主接收、持久化、重载与显式回收。插件单独重启且手表仍绑定旧传输时，可能需要重新建立导出会话。
- 熄屏探针在 `06dcb46` 上加入停帧和最终停录检查，模拟计时 960,034 ms，合成 PCM 连续 11,348,800 帧，折算 709.3 秒音频。`31ef02c` 存储修复后的合成对端另通过真实宿主联调，清理中断后可同步 229,760 帧，重复会话触发错误 8 并保留原件。
- 真机安装、断电、长时温升与续航、实体麦克风和无线链路均未验证。熄屏读回与 48 小时等效合成测试不能证明真机连续录音时长。原生保存对话框和完整服务套件仍未验收。

## 历史记录（2026-12-12 至 2026-12-16）

- 只测 Q66CN `4.100.179`，使用独立 Mirage 库和测试模块副本的 `Canopus-179.toml`。不触碰真机或私人音频。UI 尚未确认。当前目录已有 Git 仓库。
- 主机测试 45 + 22 + 44 已通过。256 KiB 分段、缺口、结束原因、授权和 48 小时等效合成测试已实现。勿照旧清单重复开发。
- 上游 Canopus `4a026746` 已合入四个模拟器测试文件，CI 通过。官方示例扫描、Daily record 安装与驻留已在 CN .179 验证。参考 `q66-test/q66cn-179/RESULT.md`。既有推送授权仅对应本次测试脚本。
- 新证据见 `q66-test/q66cn-179/background/`。独立模块在黑屏期间每秒写入 16 字节并同步，唤醒后回调继续。不能据此推断持续音频吞吐或真机功耗。服务套件有两项意外跳过，整套验收未通过。
- `q66-test/q66cn-179/pcm/` 独立合成探针已按 32,000 B/s 写出 4 个 256 KiB WAV，关机后 524,200 帧读回一致。该探针未接入业务录音器，不能证明音频采集。
- `q66-test/q66cn-179/recorder/` 已在独立测试模块中接入 Rust `Recorder`，关机后读回两段满文件和一段尾段，320,000 帧逐帧一致。空间预算仅用于测试，正式构建仍拒绝未验证采集和敏感传输。
- `q66-test/q66cn-179/recovery/` 已在独立测试模块中完成 Mirage `.179` **跨重启**恢复验证：Boot 1 封存 `1.wav`、写出未封尾奇尾 `open.tmp` 并原子落盘带 SHA-256 校验的 `prefix.bin` 后关机；Boot 2 重启后重载 Supervisor 并自动激活模块，读回 `prefix.bin` 并调用 Rust `recover_pcm` 重建 `2.wav`、完成幂等重跑与受损目标拒绝校验。两轮关机读回均通过独立校验，12 项篡改负测全部拒绝。本探针验证了正常关机后的跨重启持久性，未证明写入中强断电。
- `Mirage`（`8721f9b`）与 `qemu-miwear`（`d1f71f2eb2`）已以 `Yulimfish` 身份合入 `bes_codec` 模拟麦克风（`@0x40300000` → `DMA0` 请求线 0，16 kHz PCM16）。`q66-test/q66cn-179/e2e/` 直接链接正式 `daily_record` crate 在 Mirage `.179` 完成 **实时模拟麦克风采集 → 6 个满 256 KiB 段封存 → 写入中 `SIGKILL` 强断电 → 重启自动恢复 `7.wav` 与 `SegmentIndex`（`idx_1..8.bin`）** 端到端实测，816,640 帧（约 51 秒）逐样本零丢帧一致。
- 剩余未闭环项仅限：正式手表端 UI（待确认线框后接入 `start_recording`/`stop_recording`）、长时后台/真机麦克风波形功耗，以及上游 CanopusConnect 双端身份认证与 AstroBox 插件持久化（正式传输继续保持 fail-closed）。
- 2026-12-16（续）：1) 修复 `daily_record` 睡眠暂停/唤醒 `SegmentIndex` 连续性（`src/recording.rs` 新增 `seal_current_segment()`，`capture_pipeline.rs` 新增 `pause_for_sleep()` / `resume_from_sleep()` / `has_active_session()` 及 `CanopusFsSink::finalize()` 清理未写入的 `open.tmp`，`lib.rs` 暂停时不再写 `End`，唤醒后在同一会话内无缝续写下一段）；2) 修复并验收 `q66-test/q66cn-179/longrun/` 16 分钟熄屏长跑（`VERIFIED LONGRUN`：88 个满 256 KiB WAV + 尾段 `89.wav`，11,608,640 帧零丢帧连续无损、`elapsed=960007 ms`、`screen_off_ticks=16337`、`dropped_bytes=0`、`end_reason=NORMAL`、90 条 `DRI2` 索引）。主机测试 `daily-record-core` 48/48、`daily_record` 41/41、`astrobox` 45/45 及 `thumbv8m` `--features device` 检查全部通过。
- 2026-12-16（续 2）：核查上游 `AstroBox-NG`（`4d2e932`）插件系统，确认 v4 运行时通过 `preopened_dir(&self.plugin_root, ".", FsPerms::ReadWrite)` 提供插件目录读写（暂无独立 KV/storage WIT 接口）。在 `astrobox/src/persist.rs` 新增 `FsPersistStore`（原子写 `./persist/{id}.wav` + `.meta.json` 并校验 WAV 头与长度，忽略损坏或残留 `.tmp` 文件），并在 `astrobox/src/sync.rs` 替换原内存 `SessionPersistStore`（新增 `./segments/` 残留 `.part`/`.wav` 清理并避免持久化失败被 `Synced N segments` 覆盖）。
- 2026-12-16（续 3）：依据上游 `AstroBox-NG`（`e6dc16b`）/ `AstroBox-NG-Module-PluginSystem`（`f1eebbd`）持久化目录契约，在 `astrobox/manifest.json` 保持 `api_level: 4` 并新增 `"id": "com.yulimfish.daily-record"` 与 `"storage_dirs": true`（挂载跨插件升级/重装保留的 `/data` 与 `/cache`），将 `astrobox/src/persist.rs`（`DEFAULT_PERSIST_ROOT = "/data/persist"`）与 `astrobox/src/sync.rs`（`SEGMENTS_DIR = "/data/segments"`）迁移至 `/data/persist` 与 `/data/segments`，并修复 `q66-test/q66cn-179/transfer/run_transfer179.py` 第 12 行 `MAIN_REPO = WT_ROOT`。`astrobox` 主机测试 48/48 通过，`build/astrobox/dist/daily-record.abp`（173,704 B）已重新打包；`AstroBox.app` / Mirage GUI 联调暂未开始。
- 2026-12-16（续 4）：完成后端/运行时/Mirage 联调验证并启动双端至可交互状态：1) 修复 `q66-test/q66cn-179/transfer/run_transfer179.py` 中 `aeris-ui` 相对路径重写，执行 `setup`+`boot` 启动 `Daily-Q66-Connect`（`56:99:FC:76:71:25`，`127.0.0.1:61998`，`authkey=118f3899d6c01be5f7773982cd918615`，`daily_record.ko` `state:13`，已种入 `1.wav` 与 `idx_1.bin`）；2) 升级全局 `stable` 工具链至 `rustc 1.100.1` 并使用 `CARGO_TARGET_DIR=/tmp/astrobox-ng-target`（因 `/Volumes/Yulimfish` 仅剩 ~35 MiB 空间）编译运行 `AstroBox-NG`（`e6dc16b` / `pluginsystem` `f1eebbd`）；3) `pluginsystem` 单元测试 94/94 通过，`ASTROBOX_V4_TEST_COMPONENT=.../astrobox_plugin_daily_record.wasm` 通过 `v4::runtime::tests::level4_component_satisfies_host_contract`；4) `bluetooth --example emulator` 与 `Daily-Q66-Connect` 完成蓝牙配对（`miragectl tap 106 460`）、绑定（`key type 7`）、RFCOMM ch 5 建链并读取设备信息（`QEMU15036793407965` / `4.100.179` / `80%`）；5) `AstroBox-NG`（`pnpm tauri:dev`）与 `Mirage` 均已运行就绪，因 macOS 无辅助功能权限（`System Events` `-1712`）未自动点击 GUI，待人工在窗口中完成 `Refresh` / `Sync from Watch` / `/data/persist` / `Export Stitched WAV` 交互验收。
- 2026-12-16（续 5）：使用真实 `AstroBox-NG` `pluginsystem` + `corelib::device::canopus::connect` + `bluetooth::emu` 编写 `/tmp/astrobox-mirage-e2e` 直连 Mirage `Daily-Q66-Connect` 完成端到端自动化联调：1) 发现并修复 `astrobox/manifest.json` 缺失必填字段 `icon`（`PluginManager::add_from_abp` 此前报 `missing field 'icon'`），补充 `"icon": ""` 并重打包 `build/astrobox/dist/daily-record.abp`；2) 确认 `Daily-Q66-Connect` 冷启动后需切至 `000000000031` 安装器表盘并点击运行以加载 Canopus Supervisor，随后 `CanopusDeviceInfo` 正常返回；3) 在真实 `PluginManager` 内完成 `add_from_abp`、`Refresh`、`Sync from Watch`（通过真实 RFCOMM + CanopusConnect 拉取 `1.wav` 4,140 B 至 `/data/persist/0391612f0cf079c32316e86df37d0d10.wav` 与 `.meta.json`），以及 `disable`/`enable` 重载后持久化回显 `Downloaded Segments (1)` 与 `Export Stitched WAV (1 segs)`。仅 GUI `NSSavePanel` 导出保存弹窗受 macOS 辅助功能限制待人工点击。

- 2026-12-16（续 4）：完成真机联调前全链路安全与功能加固（5 路子代理分两波并行开发与 Mirage `.179` 实测）：1) Watch 端 `storage.rs`/`capture_pipeline.rs`/`sender.rs` 修复 `MAX_SNAPSHOT_ENTRIES` 32 段上限瘫痪、实现 `FsBackend::commit` 传完即删与空归档槽自动回收、实现 `rot.tmp` 防断电多会话归档轮转（解决二次录音 `SessionMismatch` 与孤立 `.wav` 阻塞）、实现 `seg_times.bin` 原子写每段墙钟时间戳，并修复真实 Canopus FS v1 `readdir` EOF 返回码（`>0` 为 EOF）导致的 UI 线程死循环重大防变砖缺陷；2) Watch 端新增持久化 `config.bin`（`DRC1`+CRC32），UI 升级支持主动启停全天候录音（睡眠暂停态可正常停止）、`HH:MM:SS` 时长及 `Export`/`Sleep[Exp]`（默认关闭）/`AutoFree`（默认开启）三大开关，并接入真实 `buffer_usage()` 背压上报；3) AstroBox 端 `transfer.rs`/`sync.rs`/`persist.rs`/`ui.rs` 落实严格两阶段提交（先验签 fsync 落盘 `/data/persist` 再发 `COMMIT`）、修复 `transfer_id`/单调 `request` 绑定以支持 >32 段分批同步与 `Auto-Sync` 轮询、支持时间戳展示与导出命名，重打包 `build/astrobox/dist/daily-record.abp`（179,352 B）；4) `q66-test/q66cn-179/antibrick/` 与 `q66-test/q66cn-179/sync_reclaim/` 均基于未修改正式 `daily_record.ko` 在 Mirage `.179` 全项通过（含损坏文件开机防变砖自愈与 `AstroBox-NG` 2 会话 3 段传完即删 `remaining_wavs=[]`）。全量主机测试 `daily-record-core` 48/48、`daily_record` 76/76、`astrobox` 64/64 及 ARM `thumbv8m --features device` 检查全部通过。

## 历史交接（以下进度、版本和命令可能过时）

- **更新日期**：2026-12-12
- **工作目录**：`/Volumes/Yulimfish/Projects/Daily record`（独立目录，非 Git 仓库）
- **默认目标固件**：`xiaomi-band-11-4.100.139`（Q66CN `user-4.100.139-cn-202608280000`，另有 `xiaomi-band-11-4.100.179` 隔离启动与静态 L2 依据）
- **当前总体状态**：核心存储/恢复/索引与双端协议状态机已在主机侧实现并通过单元测试；端侧与插件侧均保持 **fail-closed**（拒绝未验证采集与敏感传输）。两版 Q66CN 固件已在 Mirage 隔离环境启动至语言设置页；尚无真实麦克风采集、固件模块装载或真机验证证据。

---

## 1. 目标与用户要求

基于 `DESIGN.md`（第 1–250 行）与 `PLAN.md`（第 1–56 行），本项目为小米手环 11（Q66 / BES2700-best1503）开发 Canopus 模块 `daily_record` 及配套 AstroBox NG 插件，核心用户要求如下：

1. **全天候记录目标**：用户在手表端手动开始后，在返回表盘、自然熄屏及跨午夜时持续采集录音，随时可查看状态并手动停止；**一般不以固定时长限制会话**，实际持续时长取决于可用空间、码率、供电与可用传输链路。
2. **高度小段策略**：按封存文件字节预算（当前设计基准 `256 KiB` 含 44 B WAV 头）频繁封存小段，避免长时未落盘丢数据。
3. **能同步则尽早同步**：当连接、安全条件与用户本次会话授权均有效时，通过 AstroBox 插件尽早逐段接收已封存段，无需等待整次录音结束；离线时继续本地记录，恢复连接后按**最旧优先**自动补传。
4. **存储小与默认保留原件**：Q66 `/data` 标称仅 `384 MiB`，且**默认不自动删除表端录音原件**（已同步段仍占表端空间，可选回收默认禁用且当前未实现）；空间不足或能力缺失时必须安全停录并保留已封存文件。
5. **Mirage 隔离测试**：使用 Mirage 隔离库与合成信号验证 Q66 固件行为，严禁接触真机、私人录音或修改参考仓库。

---

## 2. 工作流状态表

> 状态口径严格区分：**「已实现但仅主机测试」**、**「已在 Mirage 启动固件」**、**「真实设备未验证」**。

| 工作流阶段 | 状态标签 | 已实现文件路径 | 测试数量与本轮实测证据 | 未完成项 |
| --- | --- | --- | --- | --- |
| **1. 规格与计划设计** | 已完成修订（UI 线框待确认） | `DESIGN.md`（1–250 行）<br>`PLAN.md`（1–56 行） | 文档已对齐全天候小段、背压、逐段确认、fail-closed 边界与 Mirage L0–L4 分层验收矩阵 | 1. `DESIGN.md` 第 2 节 ASCII UI 线框尚未获用户明确确认<br>2. `src/recording.rs:5` 默认预算仍为旧值 `64 KiB`，待与 `DESIGN.md:105` 的 `256 KiB` 对齐<br>3. L0/L3 48 小时全天候合成验收（`DESIGN.md` §6.2）尚未执行 |
| **2. 录音存储、索引与恢复** | **已实现但仅主机测试**（`thumbv8m` 交叉检查通过；**真实设备未验证**） | `Cargo.toml`（`daily-record-core`）<br>`src/lib.rs`<br>`src/session.rs`<br>`src/recording.rs`<br>`src/recovery.rs`<br>`src/journal.rs`<br>`src/segment_index.rs`<br>`src/server.rs`<br>`tests/*.rs`（共 9 个测试文件） | 隔离 `cargo test --offline` **实测通过 37 项**（`journal` 6 + `recording` 10 + `recording_integration` 1 + `recovery` 6 + `segment_index` 3 + `server` 3 + `session` 6 + `wire` 2；另 `tests/file_sink.rs` 因 `#![cfg(feature = "std")]` 跑 0 项）；<br>`cargo check --offline --target thumbv8m.main-none-eabi` 退出 `0` | 1. 缺 Canopus 真实 VFS 存储适配器与真实麦克风采集适配器<br>2. 缺预开下一段文件、自动孤段枚举与 WAV 头校验<br>3. `segment_index` 尚不支持缺口（gap）与结束原因（reason）字段，未接入设备端<br>4. 修复或移除过时的 `tests/file_sink.rs`（引用不存在的 `feature = "std"` 与 `file_sink` 模块） |
| **3. 手表端 Canopus 模块与发送协议** | **已实现但仅主机测试**（双目标 ELF 交叉编译与 `verify` 通过，模块未装载运行；**真实设备未验证**） | `daily_record/Cargo.toml`<br>`daily_record/Canopus.toml`（`.139`）<br>`daily_record/Canopus-179.toml`（`.179`）<br>`daily_record/src/lib.rs`<br>`daily_record/src/protocol.rs`<br>`daily_record/src/endpoint.rs`<br>`daily_record/src/sender.rs`<br>`daily_record/src/protocol_tests.rs`<br>`daily_record/src/sender_tests.rs` | 1. 预编译主机测试二进制 `daily_record/build/protocol-tests`（3 项）与 `daily_record/build/sender-tests`（4 项）**实测通过 7 项**<br>2. 当前源码执行 `cargo test --offline` **编译失败**（`E0432: unresolved import crate::consent` 于 `sender_tests.rs:43`，仅新增 1 项测试 `continuous_consent_reauth_and_stop_boundaries` 引用了未创建的 `consent.rs`）<br>3. 两版产物 `daily_record/build/xiaomi-band-11-4.100.{139,179}/daily_record.elf`（各 9,880 B，`resident_bytes: 5313`）经 `canopus verify` 均为 `ok: true`（0 errors, 0 warnings） | 1. 补全或清理 `daily_record/src/consent.rs` 使 `cargo test --offline` 恢复编译通过（共 8 项测试）<br>2. 生产构建中 `UnverifiedBackend` 与 `DeviceTransport::generation() -> None` 固定 fail-closed（仅响应 `HELLO` 返回 `CAPS`，其余返回 `ERROR 2`）<br>3. 未打包 `.canopus` 归档，未在 Mirage 装载运行（L1/L2 未执行） |
| **4. AstroBox 插件接收与导出** | **已实现但仅主机测试**（已生成 `-incomplete.abp` 包，未在 AstroBox 宿主运行；**真实设备未验证**） | `astrobox/Cargo.toml`<br>`astrobox/manifest.json`<br>`astrobox/scripts/build_dist.py`<br>`astrobox/src/lib.rs`<br>`astrobox/src/wire.rs`<br>`astrobox/src/control.rs`<br>`astrobox/src/manifest.rs`<br>`astrobox/src/storage.rs`<br>`astrobox/src/receiver.rs`<br>`astrobox/src/transfer.rs`<br>`astrobox/src/adapter.rs`<br>`astrobox-wit/` | 1. 隔离 `cargo test --offline --target aarch64-apple-darwin` **实测通过 20 项**（`wire` 3 + `control` 5 + `manifest` 2 + `storage` 2 + `receiver` 3 + `transfer` 5）<br>2. 已存在构建产物 `build/astrobox/dist/daily-record-incomplete.abp`（45,050 B，内含 381 B `manifest.json` 与 121,998 B `astrobox_plugin_daily_record.wasm`） | 1. `Transfer` 仅有 `#[cfg(test)] fn test_new`，生产入口 `adapter::request_recordings()` 固定返回 `Err("E_PEER_UNVERIFIED")`<br>2. UI 渲染与事件回调（`on_ui_render` / `on_ui_event`）与 `dialog::save-file-*` 另存流程尚未接入<br>3. 未在 AstroBox NG 宿主中加载验证持久目录与 L4 联通 |
| **5. Mirage 固件隔离环境** | **已在 Mirage 启动固件**（到达语言页并正常关机；**真实设备未验证**） | `q66-test/RESULT.md`<br>`q66-test/boot.png`<br>`q66-test/library/`（`.139`）<br>`q66-test/q66cn-179/RESULT.md`<br>`q66-test/q66cn-179/boot.png`<br>`q66-test/q66cn-179/doctor.txt`<br>`q66-test/q66cn-179/boot-check.log`<br>`q66-test/q66cn-179/library/`（`.179`） | `.139` 与 `.179` 均在独立库中创建未绑定 `q66` / `best1503` 设备，启动 30 秒后截取 `212×520` 中文“设置语言”画面（`boot.png` 各 15 KiB），随后正常关机且 QEMU 进程退出 | 1. 未跳过语言设置/OOBE，未验证触摸输入<br>2. 未安装 Canopus Installer 表盘或加载 Supervisor / `daily_record` 模块<br>3. 缺少 AstroBox smoke bridge 与 Facetory 打包器，无法直接跑完整端到端安装流水线 |

---

## 3. 已确认的平台阻塞与证据

以下 6 项阻塞均已从本机参考仓库与测试记录核实：

| # | 阻塞项 | 具体事实与影响 | 证据文件与行号 |
| --- | --- | --- | --- |
| 1 | **公开 SDK 无麦克风采集服务** | Canopus Supervisor 服务表（`CANOPUS_SVC_MODULE=0` 至 `CANOPUS_SVC_QUICKAPP=15`）不含麦克风或录音服务组；参考项目 Lyra 仅使用受限的私有播放设备 `/dev/canopus_audio`（`IOC_SET_FORMAT` / `IOC_START` 等播放 ioctl）。因此 `.139` 默认必须 fail-closed 显示 `E_CAPTURE_UNAVAILABLE`（“当前固件未提供可用录音接口”），严禁调用未批准私有符号。 | `/Volumes/Yulimfish/Projects/Canopus/sdk/c/canopus_services.h:9–23, 35–55`<br>`/Volumes/Yulimfish/Projects/Canopus-App-LyraPlayer/crates/lyra-player-device/src/target/audio.rs:1–31`<br>`/Volumes/Yulimfish/Projects/Daily record/DESIGN.md:38` |
| 2 | **Q66CN `.139` 无 `CanopusConnect`** | `.139` 目标包 `capabilities = []`，所有再生符号均为 `restricted/PENDING`，无 `l2-sram-probe.json`；Canopus 服务规格与 Lyra 文档均确认 `.139` 不提供 `ctx->connect`（`canopus_services_has(ctx, CANOPUS_SVC_CONNECT, 1)` 为假）。`.139` 只能验证 `E_CONNECT_UNAVAILABLE` 提示，无法走插件传输。 | `/Volumes/Yulimfish/Projects/Canopus/targets/xiaomi-band-11-4.100.139/target.toml:6–10, 24–25, 37–39`<br>`/Volumes/Yulimfish/Projects/Canopus/docs/canopus-services-specification.md:397–402`<br>`/Volumes/Yulimfish/Projects/Canopus-App-LyraPlayer/README.md:13–19`<br>`/Volumes/Yulimfish/Projects/Canopus-App-LyraPlayer/plugins/astrobox-lyra-import/README.md:6–7` |
| 3 | **手表端无法验证插件身份、独占性与加密** | Watch 侧 `canopus_supervisor_connect.c` 仅记录监听者的 `module_id` 字节串和 `uint32_t peer = l2_peer()`，`remote_listening()` 只表明当前手机会话里有监听该模块 ID 的实体，不向模块暴露插件身份、独占路由或信道加密证明。AstroBox 宿主侧 `canopusconnect.rs` 仅按 `{permission}\0{addr}\0{module}` 在本地询问前端并缓存授权，WIT `device-info` 仅提供 `name` 与 `addr`。缺失双向认证契约前，真实敏感传输必须保持关闭（返回 `E_PEER_UNVERIFIED`）。 | `/Volumes/Yulimfish/Projects/Canopus/manager/service/canopus_supervisor_connect.c:19–24, 83–107, 175–219`<br>`/Volumes/Yulimfish/Projects/AstroBox-NG/src-tauri/modules/pluginsystem/src/v4/host/canopusconnect.rs:87–128`<br>`/Volumes/Yulimfish/Projects/Daily record/astrobox-wit/deps/astrobox-psys-host-v4.wit:297–305, 608–622`<br>`/Volumes/Yulimfish/Projects/Daily record/DESIGN.md:134` |
| 4 | **AstroBox 插件目录跨重启/升级保留未证实** | AstroBox v4 运行时通过 `preopened_dir(&self.plugin_root, ".", FsPerms::ReadWrite)` 给插件提供当前目录读写权限，但 `PluginRuntimeV4::relocate` 可重定位目录，且 `PluginManager` 在更新/回滚阶段会对 `plugin_root/<name>` 执行重命名备份与 `remove_dir_all`。宿主契约尚未证明宿主退出重启、插件升级或卸载后的持久保留与断电刷盘语义，未证实前禁止真实接收并发送 `COMMIT`。 | `/Volumes/Yulimfish/Projects/AstroBox-NG/src-tauri/modules/pluginsystem/src/v4/runtime.rs:300–324`<br>`/Volumes/Yulimfish/Projects/AstroBox-NG/src-tauri/modules/pluginsystem/src/manager.rs:320–352, 441–474`<br>`/Volumes/Yulimfish/Projects/Daily record/DESIGN.md:180–182` |
| 5 | **官方 `band11_smoke.py 179` 硬编码 TC 固件** | `/Volumes/Yulimfish/Projects/Canopus/scripts/emu/band11_smoke.py`（注：位于 `Canopus` 仓下，非 `Mirage` 仓）第 21–22 行硬编码 `FIRMWARE = {"155": "miwear.watch.q66tc_v4.100.155_full_f1c824fe", "179": "miwear.watch.q66tc_v4.100.179_full_a93678a9"}`，第 115 行检查该固件 ID 不在 `firmware list` 中即 `sys.exit(77)`；而本机可用固件为 CN 包 `miwear.watch.q66cn_v4.100.179_full_a93678a9`，且该脚本会直接构建并写入参考路径，不能直接用于 CN 测试。 | `/Volumes/Yulimfish/Projects/Canopus/scripts/emu/band11_smoke.py:21–22, 114–117`<br>`/Volumes/Yulimfish/Projects/Daily record/q66-test/q66cn-179/RESULT.md:23` |
| 6 | **`doctor --full` 退出 77 缺 bridge / Facetory / Canopus CLI** | 在 `q66-test/q66cn-179` 隔离环境中运行 `python3 /Volumes/Yulimfish/Projects/Canopus/scripts/emu/mirage.py doctor --full` 实际退出码 `77`：`miragectl` 与 `QEMU 11.1.2` 可用，但默认路径缺少 `AstroBoxBridge/target/smoke`、`Facetory/.../package_lua_watchface` 与 `Canopus/target/debug/canopus`（注：本项目已在 `build/canopus-cli/debug/canopus` 自行编译出可用 `canopus` CLI）。 | `/Volumes/Yulimfish/Projects/Canopus/scripts/emu/mirage.py:36–58`<br>`/Volumes/Yulimfish/Projects/Daily record/q66-test/q66cn-179/doctor.txt:1–10`<br>`/Volumes/Yulimfish/Projects/Daily record/q66-test/q66cn-179/RESULT.md:22` |

---

## 4. 已确认的固件测试事实

1. **Q66CN `4.100.139` 隔离启动事实**（证据：`q66-test/RESULT.md:3–11`、`q66-test/create.log:1`、`q66-test/boot.png`）：
   - 固件包：`miwear.watch.q66cn_v4.100.139_full_a02b7af5.bin`（66,701,577 B，归档 SHA-256 `a02b7af5959e1bb98d35a5b98dca075dd0aa8a4e02ebe00b8d6f7ec1fe9a1c16`），导入至隔离库 `/Volumes/Yulimfish/Projects/Daily record/q66-test/library`。
   - 模拟设备：`Daily-Q66`（UUID `27F82D56-A644-49C4-8B6C-488263B1D8DF`，`q66` / `best1503`，`--unbound --no-shell`），使用 QEMU `11.1.2` 启动。
   - 画面与关机：启动 30 秒后截取 `/Volumes/Yulimfish/Projects/Daily record/q66-test/boot.png`（15 KiB，分辨率 `212×520`），显示中文“设置语言”界面；随后 `miragectl shutdown` 正常关停，QEMU 进程退出。
2. **Q66CN `4.100.179` 隔离启动与 AP 哈希事实**（证据：`q66-test/q66cn-179/RESULT.md:7–19`、`q66-test/q66cn-179/boot-check.log:1–21`、`q66-test/q66cn-179/boot.png`）：
   - 固件包：`miwear.watch.q66cn_v4.100.179_full_a93678a9.bin`（66,683,899 B，归档 SHA-256 `a93678a9bfff68dfa36fe3ff59f8ae2c4040156c75d7559bd3fe2ab2e90ac951`），导入至隔离库 `/Volumes/Yulimfish/Projects/Daily record/q66-test/q66cn-179/library`。
   - **AP 镜像哈希匹配**：导入后的 `vela_ap.bin` SHA-256 为 `307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b`，与 `/Volumes/Yulimfish/Projects/Canopus/targets/xiaomi-band-11-4.100.179/target.toml:15` 及 `targets/xiaomi-band-11-4.100.179/evidence/l2-sram-probe.json:7` 记录的固件哈希**完全一致**（该证据状态仍为 `STATIC_RECOVERED`、`device: "not_probed"`、`approval_state: "PENDING"`）。
   - 画面与关机：设备 `Daily-Q66CN-179`（UUID `EAEE38C0-E44E-460B-94B3-B5F80264C27F`）启动 30 秒后截取 `/Volumes/Yulimfish/Projects/Daily record/q66-test/q66cn-179/boot.png`（15 KiB，分辨率 `212×520`），显示语言设置界面，随后正常关停且 QEMU 进程退出。

---

## 5. 关键设计参数与容量冲突（以 `DESIGN.md` 为准）

| 参数 / 指标 | 规格值（`DESIGN.md` 依据） | 说明与边界条件 |
| --- | --- | --- |
| **单段字节上限 `B`** | **`256 KiB`（`262,144 B`，含 44 B WAV 头）**（`DESIGN.md:105`） | 按剩余字节可容纳的完整 PCM 帧数切换，不用时间触发；16 kHz 单声道 PCM16 下每段 `131,050` 帧（约 `8.19 秒`），每日约 `10,549` 个文件，额外逻辑写开销约 `2.36%`（注：`src/recording.rs:5` 常量仍为 `64 KiB` 待更新） |
| **试验预留空间 `R`** | **`max(8 MiB, 平台系统余量 + 最坏封存/恢复/索引/回执写入量)`**（`DESIGN.md:121`） | 8 MiB 为待实测设计下限，未证明够用前不开放正式采集 |
| **低空间预警与停录阈值** | **预警 `A ≤ 8B`（`2 MiB`）**；**停录 `A < B`（`256 KiB`）**（`DESIGN.md:121`） | 净余 `A = F − R − Q`（检查算术，负值归零）；`A ≤ 8B` 提前告警，`A < B` 拒绝新段并安全封存已接受帧；容量未知或外部突增占用时立即停采 |
| **采集与传输背压阈值** | **采集缓冲 `≥ 75%` 暂停新 `READ`，排空至 `< 25%` 恢复**（`DESIGN.md:142`） | 写入跟不上时先停传再安全停采；队空轮询 `LIST` 按 `1s / 2s / 4s` 退避（上限 4s）；单块重试 `1s / 2s / 4s` 最多 3 次；仅允许 1 个在途块 |
| **确认、补传与回收策略** | **逐段确认**（`COMMIT` → `RECEIPT`）、**最旧优先补传**、**默认禁回收**（`DESIGN.md:142, 144, 164`） | 每段独立持久发布后立即 `COMMIT`，不等待会话结束；断连恢复按持久封存顺序先处理最旧段；首版未实现自动回收，同步同意不含删除权，未来即使启用也仅在低空间时最旧优先逐段回收至 `A > 8B` 即止 |
| **线框与控制帧上限** | 单帧最大 **`480 B`**（32 B 固定小端头 + 最多 **`448 B`** 载荷，IEEE CRC32）（`DESIGN.md:150–152`） | 控制消息采用 RFC 8949 核心确定性 CBOR；令牌空闲 `60 秒` 过期，人工确认超时 `30 秒` 视作拒绝，普通请求超时 `5 秒` |
| **容量与码率冲突** | **PCM 日增量约 `2.575 GiB`** vs **`/data` 标称 `384 MiB`**（`DESIGN.md:103, 117`） | 16 kHz 单声道 PCM16 速率 `32,000 B/s`（`31.25 KiB/s`），24 小时原始数据 `2,764,800,000 B ≈ 2.575 GiB`；Q66 `/data`（196,608 页 × 2,048 B = `384 MiB`）即使全空且零开销也仅够约 **`3.50 小时`**。离线保存整天需净平均码率低于约 **`37.3 kbit/s`**（且扣预留）；v1 仅支持 PCM WAV，故依赖在线尽早同步，离线超容量时安全停录 |

---

## 6. 建议接续顺序与推荐模型

| 顺序 | 阶段任务 | 建议模型与推理档位 | 核心动作与产出 |
| --- | --- | --- | --- |
| **Step 1** | **设计裁决与规格对齐** | **`gemini-neon` (`medium`)** | 1. 决定 `daily_record/src/consent.rs` 与 `src/segment_index.rs`（gap/reason 字段）接口契约<br>2. 决定 `DEFAULT_SEGMENT_BUDGET_BYTES` 从 `64 KiB` 迁至 `256 KiB` 及 `tests/file_sink.rs` 清理方案<br>3. 若需界面改动，先向用户提交 ASCII 线框确认（未获确认前不动 UI） |
| **Step 2** | **主机代码补齐与 L0/L3 合成验收** | **`gemini-hydrogen` (`medium`)** | 1. 修复 `daily_record` 缺失的 `consent` 模块使 `cargo test --offline` 全绿<br>2. 将 `src/recording.rs`、`src/segment_index.rs` 与 `daily_record/src/sender.rs` 对接，补充 `DESIGN.md` §5.4 全部故障向量与 §6.2 48 小时跨午夜/384 MiB 边界/吞吐背压合成测试<br>3. 更新并重新验证 `.139` / `.179` ELF 与插件包 |
| **Step 3** | **平台接口核查与独立代码审计** | **`commandcode/deepseek-v4.1-flash` (`high`)** | 1. 只读检索 `Canopus` / `AstroBox-NG` / `Mirage` 中可用工具链路径与宿主存储/认证契约<br>2. 对 Step 2 改动执行全新上下文只读审计（对照 `DESIGN.md` 逐项核查 fail-closed 边界与数据保留条件） |

---

## 7. 复现命令清单（离线与隔离缓存）

所有命令均使用项目隔离的 `CARGO_HOME`、`RUSTUP_HOME` 与 `CARGO_TARGET_DIR`，不联网、不污染全局环境。

### 7.1 根 crate（`daily-record-core`）存储/恢复/索引/协议测试（实测通过 37 项）

- **工作目录**：`/Volumes/Yulimfish/Projects/Daily record`
- **命令**：
  ```sh
  CARGO_HOME="/Volumes/Yulimfish/Projects/Daily record/build/cargo-home" \
  RUSTUP_HOME="/Volumes/Yulimfish/Projects/Daily record/build/rustup-home" \
  CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/Daily record/build/recording-tests" \
  cargo test --offline
  ```
- **预期输出**：退出码 `0`；共运行 9 个测试二进制，总计 **`37 passed; 0 failed`**（`journal`: 6、`recording`: 10、`recording_integration`: 1、`recovery`: 6、`segment_index`: 3、`server`: 3、`session`: 6、`wire`: 2；`file_sink`: 0 且带 `unexpected cfg condition value: std` 警告）。

### 7.2 根 crate 嵌入式目标检查（实测退出 0）

- **工作目录**：`/Volumes/Yulimfish/Projects/Daily record`
- **命令**：
  ```sh
  CARGO_HOME="/Volumes/Yulimfish/Projects/Daily record/build/cargo-home" \
  RUSTUP_HOME="/Volumes/Yulimfish/Projects/Daily record/build/rustup-home" \
  CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/Daily record/build/recording-thumb-check" \
  cargo check --offline --target thumbv8m.main-none-eabi
  ```
- **预期输出**：`Finished dev profile ...` 退出码 `0`。

### 7.3 手表端模块（`daily_record`）主机测试与目标检查

- **工作目录**：`/Volumes/Yulimfish/Projects/Daily record/daily_record`
- **当前主机测试命令（目前编译失败，待修复 `consent` 导入）**：
  ```sh
  CARGO_HOME="/Volumes/Yulimfish/Projects/Daily record/build/cargo-home" \
  RUSTUP_HOME="/Volumes/Yulimfish/Projects/Daily record/build/rustup-home" \
  CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/Daily record/daily_record/build/host-test" \
  cargo test --offline
  ```
  - **当前实际输出**：退出码 `101`，报 `error[E0432]: unresolved import crate::consent`（`src/sender_tests.rs:43:16`）。
- **已编好的独立测试二进制（修复前可复跑验证既有 7 项测试）**：
  ```sh
  "/Volumes/Yulimfish/Projects/Daily record/daily_record/build/protocol-tests"
  "/Volumes/Yulimfish/Projects/Daily record/daily_record/build/sender-tests"
  ```
  - **预期输出**：分别输出 `3 passed; 0 failed` 与 `4 passed; 0 failed`（合计 7 项），退出码均为 `0`。
- **嵌入式目标检查与 ELF 验证命令（实测退出 0）**：
  ```sh
  CARGO_HOME="/Volumes/Yulimfish/Projects/Daily record/build/cargo-home" \
  RUSTUP_HOME="/Volumes/Yulimfish/Projects/Daily record/build/rustup-home" \
  CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/Daily record/daily_record/build/cargo" \
  cargo check --offline --target thumbv8m.main-none-eabi

  "/Volumes/Yulimfish/Projects/Daily record/build/canopus-cli/debug/canopus" verify \
    "/Volumes/Yulimfish/Projects/Daily record/daily_record/build/xiaomi-band-11-4.100.139/daily_record.elf" \
    --target xiaomi-band-11-4.100.139 --targets-dir /Volumes/Yulimfish/Projects/Canopus/targets --json

  "/Volumes/Yulimfish/Projects/Daily record/build/canopus-cli/debug/canopus" verify \
    "/Volumes/Yulimfish/Projects/Daily record/daily_record/build/xiaomi-band-11-4.100.179/daily_record.elf" \
    --target xiaomi-band-11-4.100.179 --targets-dir /Volumes/Yulimfish/Projects/Canopus/targets --json
  ```
  - **预期输出**：两次 `canopus verify` 均输出 `"ok": true`、`"errors": []`、`"warnings": []`、`"resident_bytes": 5313`（`.139` SHA-256 `eeb8df2c051e4a7ecacad4c71c0c619ec6a96c63e1922dc375bdc83a67394b37`，`.179` SHA-256 `68ed4d94368c3aad7876d3b79ac7bab56ab5a711083c208b1971c2f7e7c34f01`），退出码 `0`。

### 7.4 AstroBox 插件（`astrobox`）主机测试（实测通过 20 项）

- **工作目录**：`/Volumes/Yulimfish/Projects/Daily record/astrobox`
- **命令**（必须指定本机 `--target`，否则默认 `wasm32-wasip2` 无法在 macOS 直接跑测试）：
  ```sh
  CARGO_HOME="/Volumes/Yulimfish/Projects/Daily record/build/cargo-home" \
  RUSTUP_HOME="/Volumes/Yulimfish/Projects/Daily record/build/rustup-home" \
  CARGO_TARGET_DIR="/Volumes/Yulimfish/Projects/Daily record/build/astrobox" \
  cargo test --offline --target aarch64-apple-darwin
  ```
- **预期输出**：退出码 `0`，输出 **`20 passed; 0 failed`**。

---

## 8. 接续限制

1. **UI 线框未获批准**：`DESIGN.md` 第 2 节 ASCII 线框尚未得到用户明确确认，接续者**不得编写或修改任何手表端或插件端 UI 界面代码**。
2. **严禁伪造能力与绕过安全边界**：
   - 禁止在正式构建中包含合成音频输入、模拟采集、模拟授权入口或常亮显示锁替代熄屏测试；
   - 缺失已批准采集接口或自然熄屏持续执行保障时，保持 `E_CAPTURE_UNAVAILABLE` / `E_BACKGROUND_UNAVAILABLE`；
   - 缺失经审查的对端身份、独占路由与加密契约时，真实敏感传输保持拒绝（`E_PEER_UNVERIFIED`），禁止传输目录、清单、令牌或音频。
3. **默认不自动删除录音**：同步同意不含删除权，首版保持自动回收禁用；任何条件下均不得覆盖或删除用户已有无关文件。
4. **提交与越界**：
   - 2026-12-14 用户已明确授权本轮 `git add`/`commit`/`push`（提交 `8b99c2c`，`main` 已推送 origin）；除该授权外仍禁止任何包发布操作；
   - 所有代码与产物修改严格限定在 `/Volumes/Yulimfish/Projects/Daily record` 目录内，禁止修改 `Canopus`、`Canopus-App-LyraPlayer`、`AstroBox-NG`、`Mirage` 等参考仓库，禁止触碰真机、真实固件包或私人录音。

---

## 9. 未验证清单（无真实设备或真实音频证据）

以下事项**均尚未获得真实设备、真实音频或真实双端运行证据**，任何后续报告不得将其写成已通过：

1. **真实麦克风采集与音质**：未在真机或模拟器上接通真实麦克风硬件/驱动采集（当前公开 SDK 无采集服务组）。
2. **自然熄屏持续采集与功耗**：Mirage `.179` 已有 `q66-test/q66cn-179/longrun/` 16 分钟熄屏录制探针（结果以该目录 `run.log` 与 `verify.py` 为准）；真机仍未测量 CPU 深度休眠、耗电与温升。
3. **表端真实文件系统与断电持久性**：未在 Q66 NuttX/LittleFS VFS（`/data/canopus/m.daily_record/`）上实测剩余容量查询、同卷原子改名、`fsync` 屏障、写放大及真实断电/崩溃恢复。
4. **Q66CN 固件模块装载与运行时查询**：`.139` 与 `.179` 仅启动至语言设置页；尚未跳过引导、安装 Supervisor、装载 `daily_record.elf` 或验证 `query()` 状态输出与 `E_*` 降级提示。
5. **真实 CanopusConnect 链路与吞吐**：未在真实蓝牙或 Mirage 桥接通道上验证 `daily_record` 与 AstroBox 插件的发现、配对身份证明、独占路由、加密状态、双端互操作及实际有效上行吞吐（10–15 KiB/s 为 Lyra `.155` 导入参考值，非本项目实测）。
6. **AstroBox 宿主持久化与另存导出**：未在真实 AstroBox NG 宿主中验证插件私有目录跨重启/升级/卸载的持久保留，也未端到端调用 `save-file-start/write-chunk/finish/abort` 导出 WAV 文件。
7. **长时 48 小时合成压力测试**：`DESIGN.md` §6.2 规划的跨午夜 48 小时等效帧量、384 MiB 分区上限边界及模拟慢链路背压实验尚未执行。
8. **真实睡眠检测触发**：Mirage 无 IMU/PPG/佩戴传感器模型，无法由自然传感器输入触发 `algo_sleep`；但已通过 `q66-test/q66cn-179/sleep_inject/` 调用固件 `orb_advertise_multi_queue` / `orb_publish` 注入 `ORB_ID(algo_sleep)` 完成固件回调与 `SleepController` 暂停/唤醒实证（`VERIFIED SLEEP_INJECT`）。真机传感器链路仍待真机验证。低空间场景修复后已重测通过（`VERIFIED LOWSPACE`）。
