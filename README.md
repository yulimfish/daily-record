# 全天候记（Daily Record）

**简体中文** | [English](README.en.md)

面向小米手环 11（Q66CN `4.100.179` / BES1503）的 **Canopus** 全天候录音模块与 **AstroBox NG** 配套插件。

> [!NOTE]
> 本项目目前已在 **Mirage Q66CN `4.100.179` 隔离模拟器** 与 **AstroBox-NG 真实宿主（隔离合成对端）** 完成多轮端到端联调与防变砖验证；真机物理硬件（实体麦克风功耗/温升、真实掉电、无线吞吐）与上游对端双向认证契约仍在推进中。

---

## 界面预览（Mirage Q66CN `4.100.179` 实拍）

### 主页与录音状态
| 待机首页 | 录音中 | 菜单入口（Jump Card） |
| :---: | :---: | :---: |
| ![待机首页](docs/images/zh-home-idle.png) | ![录音中](docs/images/zh-home-recording.png) | ![菜单入口](docs/images/zh-home-scrolled.png) |

### 子页面（支持原生边缘左滑返回）
| 同步设置 | 录音片段（复选框） | 删除确认弹窗 | 高级功能 | 关于 |
| :---: | :---: | :---: | :---: | :---: |
| ![同步设置](docs/images/zh-sync.png) | ![录音片段](docs/images/zh-segments.png) | ![删除确认弹窗](docs/images/zh-segments-dialog.png) | ![高级功能](docs/images/zh-advanced.png) | ![关于](docs/images/zh-about.png) |

---

## 核心特性

- **全天候小段采集与安全存储**
  - 支持四档录音质量切换，并实时显示当前剩余可录时长（已计入固件预留空间）：
    - **高音质 16 kHz**（单声道 16-bit PCM，`32,000 B/s`，默认）
    - **超长 16 kHz**（2-bit 块自适应 ADPCM `0x5A32`，`4,250 B/s`，保留 16 kHz 频宽，60 MB 空间可录约 4.1 小时；AstroBox 导出时自动无感解码为标准 16 kHz PCM16 WAV）
    - **标准 8 kHz**（单声道 16-bit PCM，`16,000 B/s`，2 倍续航存储）
    - **超长 8 kHz**（2-bit 块自适应 ADPCM `0x5A32`，`2,125 B/s`，60 MB 空间可录约 8.2 小时；AstroBox 导出时自动无感解码为标准 8 kHz PCM16 WAV）
  - 按 `256 KiB`（含 44 B WAV 头）频繁封存小段，避免长时未落盘丢失数据；支持跨会话归档轮转（`a<slot>_*`）与持久时间戳（`seg_times.bin`）。
  - 后台长录加固：`32 KiB` SPSC 环形缓冲 + 溢出软恢复（瞬时抖动不断录）、每 `10 s` 检查点降频写入降低 NOR Flash 磨损与耗电。
- **录音片段勾选删除**
  - 位于「录音片段」子页面，使用 Aeris-UI `Checkbox` 复选框管理本地已封存片段；勾选后底部弹出红色 `Bottom` 删除按钮与 `Dialog` 二次确认弹窗（取消保留选择，退出子页面清空），删除前自动写入 `DRR1` 回收凭证以保持索引一致。
- **固件更新空间预留（默认开启）**
  - 实时查询 `/data` 分区可用空间，默认开启「固件更新预留」：按 Q66 固件 `vela_ap.bin × 2.5` 并结合当前设备 `/data` 分区块大小与总容量自动对齐计算（Q66 128 MiB `/data` 上自动预留 `29.3 MB`，关闭后回退至 `8.0 MB` 安全下限），低空间提前预警并在空间不足时安全停采封尾。
- **崩溃恢复与防变砖自愈**
  - 写入前写盘 `DRS1` 检查点与 `DRI2` 哈希链索引，异常中断后重启可自动恢复已确认 PCM 尾段。
  - 开机自动清理/隔离损坏的 `config.bin`、`session.bin`、`open.tmp` 或异常索引，不阻塞后续手动录音。
- **睡眠暂停（实验性）**
  - 位于「高级功能」子页面，支持在设备进入睡眠时自动暂停采集并在唤醒后同一会话续录（默认关闭）。
- **两阶段同步与自动空间释放（默认开启）**
  - 位于「同步设置」子页面，**导出**与**自动释放**默认开启；配套 AstroBox NG v4 插件（支持简体中文 / 繁體中文 / English 跟随系统语言）先验签并原子落盘至 `/data/persist`，校验通过后再向手表发送 `COMMIT`，支持超 32 段分批同步、断点续传（最旧优先）与拼接导出完整 WAV。
  - 开启「自动释放」后，每次删原件前先生成 `DRR1` 凭据并校验，防止误删或损坏扩散。
  - 正式模块在缺少上游可验证对端身份与加密契约前保持 **fail-closed**（拒绝敏感导出）。
- **Aeris-UI 交互与多语言跟随系统（`i18n`）**
  - 遵循 Aeris-UI Band 11 视觉规范：顶部弧形时钟与滚动缩放标题、Jump Card 子页面入口、底部贴边弧形录音/停止按钮、原生边缘滑动返回。
  - 内置 **简体中文**、**繁體中文**、**English** 三套界面文案，自动读取系统语言配置切换。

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
cargo test -- --test-threads=1
cargo check --target thumbv8m.main-none-eabi --no-default-features --features device

# 3. AstroBox 插件主机测试与 .abp 打包
cd astrobox
cargo test
python3 scripts/build_dist.py --release --package
```
