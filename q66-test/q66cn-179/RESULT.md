# Q66CN 4.100.179 隔离准备与启动检查

2026-12-12。首次启动检查之后，在独立的 Q66CN 4.100.179 Mirage 库完成了 Daily record 安装与激活验证。后续测试仅使用 .179。

## 模块安装与激活复测

使用个人 fork `yulimfish/Canopus` 的 `feat/mirage-q66cn-179` 分支、Mirage 原生 bridge（隔离副本对齐 ABI 2.0）、Facetory `package_lua_watchface`，并将 `daily_record/Canopus-179.toml` 作为测试副本的 `Canopus.toml`。运行 `band11_smoke.py 179 --region cn --module <测试副本> --activate`，校验 CN 固件 ID 和 AP 摘要后创建独立设备。

- 旧安装点击坐标和配对残留页面曾导致投递超时。返回表盘后点击安装行，安装期间保持页面唤醒。旧设备查询只读取 120 字节，改为读取完整的 124 字节后取得状态。
- [安装中](activation/installer-before.png) · [安装完成](activation/installer-after.png) · [运行日志](activation/run.log)。Supervisor 返回 `result=0`。CPC2 投递后 inbox 内有 `daily_record.cmi` 和 `daily_record.ko`。唯一槽位依次为 `3`（已安装）、`5`（已启用）、`13`（启动后驻留）。测试设备已关机。
- 启用返回 `8`（要求重启），随后显式激活返回 `5`（完成），同一轮已观察到驻留。未测试重启后的加载。
- 本次仅验证模拟器中的模块生命周期。安装期间的唤醒操作不能证明自然熄屏持续执行。尚未验证插件 CanopusConnect 握手、录音、导出或真机行为。

## 自然黑屏与文件写入（隔离探针）

在独立设备上用 [timer179](background/timer.c) 代替业务模块运行 `179 --region cn --module <探针目录> --activate`。Time v2 每秒回调一次，向模块私有文件追加 16 字节（序号、单调毫秒、最后一次屏幕事件、即时亮屏标志），调用 `sync` 和 `close`。安装完成后未申请亮屏锁。关机后从 `/canopus/m.timer179/ticks.bin` 按四个小端 uint32 读取。

- [第一轮](background/first-run.csv) 45 条，35 条即时亮屏标志为 0，最大间隔 1016 ms。
- [第二轮](background/ticks.csv) 在投递后等待期间增加 [22 秒](background/idle22.png)、[34 秒](background/idle34.png) 截图，均全黑。随后点击屏幕中央，[37 秒](background/wake37.png) 画面恢复。共 42 条连续记录，最大间隔 1013 ms。第 11–34 条即时亮屏标志为 0，第 35–39 条为 1，第 40–42 条再次为 0。见[激活日志](background/run.log)。
- 屏幕事件最后值始终为 2。Canopus `svc_background_pump` 只分发后台定时器，不轮询屏幕事件。单独使用 `is_screen_on()` 也无法区分常显和熄屏。截图仅确认采样时刻画面全黑。本次没有验证音频采样、断电恢复、深度休眠或长时持续执行。
- [服务诊断](background/services.log) 使用仅保留 .179 的 `all-services-test` 隔离副本，增加了同步返回值、Time v2 和远端监听状态的报告，不改变断言。`sync=ok`、`time=v2`、`peer=no`。26 项通过、0 项失败、2 项跳过。振动入口缺失及 QuickApp 分发缺失与脚本允许的跳过清单不一致，命令退出 1。未验证插件端收发。

## 合成 PCM 写入与封存

单独的 [pcm179 探针](pcm/probe.c) 在新建的 .179 隔离设备上运行。它每 250 ms 按实际经过时间补齐递增的合成 PCM 样本，每秒 32,000 字节。每段预先写入已知长度的 WAV 头，填满后同步、关闭并改名。仅供空测试目录单次运行，不包含在 Daily record 正式包中。

- [运行日志](pcm/run.log) 和[回调记录](pcm/trace.csv) 显示 128 次回调，末次结束于 32,791 ms。89 次即时亮屏标志为 0，包括后 3 次封存。回调内测得最大耗时 14 ms。此轮未单独截图，标志为 0 可能包含常显。
- 关机后从 `/canopus/m.pcm179/` 读回 `0.wav` 至 `3.wav` 到本地 `build/pcm179/`。每个文件 262,144 字节，单声道 16 kHz、16 位、131,050 帧。拼接 PCM 后逐帧与从 0 开始、按 65536 回绕的小端计数器比对，524,200 帧全部相同。
- 这是对模拟器定时调度和文件系统的短时验证。数据可在回调中补生成，不能证明实时采集没有丢帧。没有覆盖真实录音、业务录音器、任意时刻停止、掉电或低空间场景。

## Rust Recorder 跨段与停止封尾

[测试模块](recorder/src/lib.rs) 直接依赖仓库的 `daily-record-core`，使用 `Recorder::with_byte_budget` 接收 20 秒等效的 16 kHz 单声道合成样本。每段先预留 44 字节，封存时按实际帧数回写 WAV 头，再检查文件大小、同步、关闭并改名。末段由 `Recorder::stop()` 封存。

在与 Daily record 同级的 `Canopus` 仓库中运行 `python3 scripts/emu/band11_smoke.py 179 --region cn --module "<Daily record 绝对路径>/q66-test/q66cn-179/recorder" --activate --keep-device`。仅限新建的独立 Mirage 库与空白设备，使用原生 ABI 2 bridge。关机后用 `miragectl fs get` 从 `nand_data` 的 `/canopus/m.recorder179/` 导出所有文件到空目录，再执行 `python3 verify.py <导出目录>`。

- [激活日志](recorder/run.log)。实测用时 20,056 ms。前两段各 262,144 字节、131,050 帧，尾段 115,844 字节、57,900 帧。共 320,000 帧，逐样本与合成序列一致，且与 `done.bin` 中的封存计数相符。原始读回文件仅留在 `build/recorder-readback/`。
- 分别篡改临时副本中第二段的首个样本、尾段的 WAV 数据长度和完成标记的封存计数，[校验器](recorder/verify.py) 均拒绝。
- 探针使用固定测试预算，按经过时间补生成输入。未验证麦克风、实时采集连续性、真实容量、目录断电持久性或正式模块接入。不得用于已有数据的设备。

## 首次启动检查（历史记录）

## 固件和支持依据

- 执行 `miragectl firmware archive q66cn`，结果保存在 `archive.txt` 和本库的 `archive-cache.json`：列出 CN .139 和 .179，未列出 CN .155。选择 CN .179，未使用 TC 固件。
- `miragectl firmware download firmware-miwear.watch.q66cn-v4.100.179-06b04b64` 成功；`download.log` 保存下载和导入输出。归档完整包为 `miwear.watch.q66cn_v4.100.179_full_a93678a9.bin`，66,683,899 字节，归档 SHA-256 为 `a93678a9bfff68dfa36fe3ff59f8ae2c4040156c75d7559bd3fe2ab2e90ac951`。Mirage 下载器在导入前校验该哈希；成功后按正常行为删除原下载文件。
- 导入元数据记录 CN、4.100.179、best1503；独立计算导入的 `vela_ap.bin` SHA-256 为 `307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b`，与 Canopus `targets/xiaomi-band-11-4.100.179/evidence/l2-sram-probe.json` 的固件哈希一致。
- Canopus 的该证据标记 `STATIC_RECOVERED`、`not_probed`、`PENDING`，生成脚本针对该证据启用 L2，平台和 Connect 绑定代码据此提供相应接口。这是源码支持条件，不是本次 Connect 行为验证。旧 `docs/progress.md` 和 ADR 仍仅列 .043/.155，与当前 .179 配置存在文档差异；不提升其验证或批准状态。

## 启动证据

在 `MIRAGE_LIBRARY=<本目录>/library`、`TMPDIR=<本目录>/tmp/`、`MIRAGE_QEMU=/Volumes/Yulimfish/Mirage/External/qemu-miwear/build/qemu-system-arm` 下，使用 Mirage 自带的 `miragectl`：

1. `create Daily-Q66CN-179 --firmware miwear.watch.q66cn_v4.100.179_full_a93678a9 --profile q66 --unbound --no-shell` 成功，输出保存在 `create.log`（包含生成的测试凭据）。
2. `boot Daily-Q66CN-179` 后等待 30 秒，`screenshot Daily-Q66CN-179 <本目录>/boot.png` 获得 212×520 截图，画面为语言设置页。
3. `shutdown Daily-Q66CN-179` 成功；`list` 显示 Shut Down，`ps -p` 检查启动的 PID 已退出。完整输出见 `boot-check.log`。设备 `Logs/stdout.log` 确认为 q66 / best1503，使用本库新建的存储。

## Canopus 官方入口和本机依赖

- `python3 scripts/emu/mirage.py doctor --full` 实际退出 77，输出见 `doctor.txt`：Mirage CLI 和 QEMU 可用；默认路径下 AstroBox smoke bridge、Facetory Lua 打包器、Canopus CLI 均缺失。检查不等于全盘搜索，也不证明不存在其他副本。
- `python3 scripts/emu/band11_smoke.py 179 --module <项目目录> --activate` 是 Band 11 模块交付和激活入口；`--services` 是服务示例测试。脚本硬编码的 .179 固件 ID 是 q66tc，CN ID 与其不同；虽然本次 CN AP 哈希与 .179 target 证据一致，不能假冒 TC 或断言该脚本原样支持此 CN 包。脚本会构建并写 Canopus 项目产物、创建和删除设备，此次未执行。
- `module_smoke.py --module <项目目录> 179` 会先构建/打包并调用 Band 11 脚本；源码把退出 77 视为成功结果，因此汇总不能代替检查实际跳过状态。`mirage.py boot-smoke` 是 .043/336×480/NSH 路径，不适用于本次 Band 11。
- `clang`、`ld.lld`、Rust/Cargo、Python 可在 PATH 找到，Homebrew LLVM objcopy 文件存在；并未运行完整交叉编译或检查 ABI 版本。当前 qemu 源码历史含 `3e05ca7`，未证明现有 QEMU 二进制必然由该源码构建。官方文档还要求带 Lua 布局修复的 Facetory、兼容 Canopus 的 bridge 及匹配 ABI。

未验证触摸、配对、安装器、CanopusConnect、Daily record、麦克风或真实设备。
