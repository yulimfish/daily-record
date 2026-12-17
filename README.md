# 全天候记（Daily Record）

面向小米手环 11（Q66CN `4.100.179` / BES2700）的 **Canopus** 全天候录音模块与 **AstroBox NG** 配套插件。

> [!NOTE]
> 本项目目前已在 **Mirage Q66CN `4.100.179` 隔离模拟器** 与 **AstroBox-NG 真实宿主（隔离合成对端）** 完成多轮端到端联调与防变砖验证；真机物理硬件（实体麦克风功耗/温升、真实掉电、无线吞吐）与上游对端双向认证契约仍在推进中。

---

## 界面预览（Mirage Q66CN `4.100.179` 实拍）

| 待机界面 | 录音中界面 | 开关与设置区 |
| :---: | :---: | :---: |
| ![待机界面](docs/images/ui-idle.png) | ![录音中界面](docs/images/ui-recording.png) | ![开关与设置区](docs/images/ui-scrolled.png) |

---

## 核心特性

- **全天候小段采集与安全存储**
  - 16 kHz 单声道 16-bit PCM（`32,000 B/s`），按 `256 KiB`（含 44 B WAV 头）频繁封存小段，避免长时未落盘丢失数据。
  - 实时查询 `/data` 可用空间，低空间提前预警并在空间不足时安全停采封尾；支持跨会话归档轮转（`a<slot>_*`）与持久时间戳（`seg_times.bin`）。
- **崩溃恢复与防变砖自愈**
  - 写入前写盘 `DRS1` 检查点与 `DRI2` 哈希链索引，异常中断后重启可自动恢复已确认 PCM 尾段。
  - 开机自动清理/隔离损坏的 `config.bin`、`session.bin`、`open.tmp` 或异常索引，不阻塞后续手动录音。
- **睡眠暂停（实验性）**
  - 支持在设备进入睡眠时自动暂停采集并在唤醒后同一会话续录（通过界面开关 `睡眠 [实验]` 控制，默认关闭）。
- **两阶段同步与可选空间释放**
  - 配套 AstroBox NG v4 插件先验签并原子落盘至 `/data/persist`，校验通过后再向手表发送 `COMMIT`；支持超 32 段分批同步、断点续传（最旧优先）与拼接导出完整 WAV。
  - 默认保留手表端原件；开启 `自动释放` 后，每次删原件前先生成 `DRR1` 凭据并校验，防止误删或损坏扩散。
  - 正式模块在缺少上游可验证对端身份与加密契约前保持 **fail-closed**（拒绝敏感导出）。
- **多语言跟随系统（`i18n`）**
  - 内置 **简体中文**、**繁體中文**、**English** 三套界面文案，自动读取系统语言配置（`persist.locale` / `ro.system.language` 等）切换。

---

## 仓库结构

```text
.
├── src/                    # daily-record-core：分段录音、检查点恢复、DRI2 索引与协议状态机
├── tests/                  # 核心 crate 主机集成测试
├── daily_record/           # 手表端 Canopus ABI 2 模块（采集管线、存储、睡眠钩子、UI、i18n）
├── astrobox/               # 手机端 AstroBox NG v4 插件（WASI wasm32-wasip2，同步与导出）
├── astrobox-wit/           # AstroBox v4 WIT 接口定义
├── third_party/            # Aeris-UI 拉取脚本与 Band 11 (.179) 补丁
├── q66-test/               # Mirage Q66CN 隔离验证脚本与实测记录
├── .github/workflows/      # GitHub Actions 自动构建 .canopus 与 .abp
├── DESIGN.md               # 架构与协议设计规格
└── PLAN.md / HANDOFF.md    # 研发计划与当前交接状态
```

---

## 构建与自动打包

### GitHub Actions（CI）
仓库已配置 [.github/workflows/build.yml](.github/workflows/build.yml)：每次推送到 `main` 或发起 PR 时自动运行主机单元测试并构建产出以下 Artifacts：
- `daily-record-canopus`：`daily_record-0.1.0.canopus`（手环端模块包）
- `daily-record-abp`：`daily-record.abp`（AstroBox NG 插件包）

推送 `v*` 标签时会自动创建 GitHub Release 并附带上述产物。

### 本地测试命令
```sh
# 1. 核心存储 / 恢复 / 协议测试
cargo test

# 2. 手表端模块主机测试与 ARM 设备目标检查
cd daily_record
cargo test
cargo check --target thumbv8m.main-none-eabi --no-default-features --features device

# 3. AstroBox 插件主机测试与 .abp 打包
cd astrobox
cargo test
python3 scripts/build_dist.py --release --package
```
