# Q66CN 4.100.179 隔离准备与启动检查

2026-12-12。范围仅限本目录；没有修改此前 .139 库或证据。未安装或运行 Daily record、Canopus 模块或 Connect 测试。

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
