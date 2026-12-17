# Q66CN 4.100.179 隔离准备与启动检查

## 2026-12-17 录音和同步回归

### 最终插件与手环组合复测

`sync-v4-179.log` 使用 `bf7c13c` 的未注入插件和 `2bfde1a` 的手环源码，在已安装合成对端的 .179 关机副本上重新录制两个会话。真实 AstroBox-NG 宿主同步并重载 3 段，两个会话分别为 159,040 和 96,960 帧。`r4e/verified-time-two.log` 独立复算对象编号、WAV、清单摘要和连续 PCM。显式开启 AutoFree 后配置为 `0x06` 且 CRC 正确，未留下 WAV 或归档元数据。再单独放入 193,964 字节的孤立 WAV，LIST 返回错误 8，零下载，原件未变。

同一插件在 `r4e/boundary-mirage-5vk_ogoy.log` 中拒绝第 32 段后的损坏 End，零下载，原有 66 个文件和配置未变。`r4e/time-mirage-1icgmaun.log` 的停录和重启截图均显示 `Time missing`。宿主因零时间退出 1，插件已保存原件。用持久化目录副本重载并拼接，`r4e/zero-export-asg8tm9a/proof.log` 核对 111,404 字节、55,680 帧完全相同。

`auto-v4/retain-mirage-c9zawe2t.log` 使用独立测试包，仅把宿主的一次同步点击映射到开启自动同步。定时器事件入口和同步源码与 `bf7c13c` 相同。自动同步开启后由宿主定时器触发，重载成功，手环端 72 个归档文件和配置未变。`auto-v4/verified.log` 复算 35 段摘要及连续 11,200 帧。该测试覆盖首次定时触发。

### AstroBox v4 定时器和握手丢包

`r4c/caps-red3-joined.log` 用手环 Sender 和插件状态机复现握手回包丢失后持续超时。修复绑定后，在 Mirage 上又复现了事件入口问题。`batch-r4-caps-2eltp4bo` 丢掉第一个 CAPS 后没有收到第二包，宿主等待 240 秒退出。AstroBox v4 发送包含 `timerId`、`kind` 和 `payload` 的 JSON，插件此前直接比较整串文字，重试和自动同步均失效。`r4e/timer-red-host.log` 两项失败，修复后 80 项插件测试、4 项握手相关回归通过，覆盖过期及重复事件、连续丢包、迟到回复和重新开启导出。自动同步的触发条件在主机测试中验证。

`batch-r4-caps-2v92lqea` 使用独立注入包丢弃前四个 CAPS，超时后由测试程序再调用一次同步。真实宿主记录的前五个请求号依次为 `1, 1, 1, 1, 2`，传输号相同。`batch-r4-retain-5nwzv0k0` 使用未注入的 197,370 字节 ABP。两次均跨批同步并在重载后恢复 35 段，手环端 72 个归档文件和配置逐字节未变。`r4e/verified-caps-retain.log` 独立复算各段对象编号、WAV 和 CBOR 清单摘要、时长及连续 11,200 帧。注入包的第二次启动同步仅用于模拟用户重试。

### 时间写入失败与音频保留

`r4d/time-red2-watch.log` 复现连续三次时间写入失败后只显示 `Free: --`。修复后手环默认和合成配置各 125 项通过，覆盖最后一次重试成功时不报警。ARM release 及七个探针检查通过。用低空间探针读回的可用字节数在主机回放，确认 `Time missing` → `Low: 9.5 MB` → `Time missing`。去掉优先级判断的负对照漏报低空间。

`r4d/time-mirage-ddccd0tp.log` 在隔离副本用非空目录阻止时间临时文件写入。`batch-r4-time-ew1ou1hc` 的停录、重启截图均显示 `Time missing`。重启后采集计数归零，原 WAV 和两条 DRI2 未变。与 `r4c` 插件联调时，真实宿主因 `start_ms=0` 退出 1。已落盘的 WAV 与手环原件逐字节相同。`r4d/zero-export-sf8u93yf/proof.log` 用实际落盘目录的副本重载并调用插件拼接导出，112,044 字节、56,000 帧与原件相同。未使用原生保存对话框。

### 第四轮正式模块和熄屏探针复测

以下两项使用第四轮隔离候选 `r4d`，包括时间写入失败提示。正式模块使用默认对端策略，熄屏探针单独编译并共用采集与存储代码。

`anti-r4-179.log` 在独立 Q66CN `4.100.179` 库中完成[九步验证](antibrick/verify_antibrick.py)。安装包内的 ELF 与本次构建的 125,404 字节正式模块逐字节相同。录停、归档、设置重启保留、启动损坏、短 WAV、超长索引、同名冲突以及录音中断恢复均通过。尝试导出后界面显示 `Denied` 和 `Export: OFF`。

关机读回 `antibrick-ugzsvtqg/completed-readback/proof.log` 覆盖 7 个会话、10 份 WAV，共 669,122 帧，各会话内逐帧连续。五条 DRI2 链完整，另两份故障样本分别缺少 End 和保留 513 字节坏索引。冲突双方只差一位，均已保留。录音中关闭模拟器时 `open.tmp` 为 106,584 字节，重启后首段 131,050 帧未变，恢复尾段 53,270 帧，合计 184,320 帧。截图显示 `Recovered tail` 和 `Record`，没有自动开录。关机后无活动恢复文件。这个场景未覆盖实体手环断电。

`r4screen/run.log` 和 `pcm-proof.log` 记录[熄屏探针](longrun/run-longrun179.py)关机读回。模拟计时 960,053 ms，17,215 次回调中熄屏 16,365 次、亮屏 850 次。88 个满段加 1 个尾段，90 条 DRI2 连续且正常结束。丢弃 0 字节，缓冲峰值 1,920 字节，未触发深睡。按独立计数序列重新核对全部 11,540,800 帧和每个文件的摘要，均相符。按 16 kHz 折算音频为 721.3 秒，约为模拟计时的 75.1%。不能据此认定实体设备已经连续录满 16 分钟。

### 缺段和合法回收

`r4b/loss-red-watch.log` 复现无依据缺段仍返回成功、空归档证据被删和启动时继续发布等四个失败。修复后默认和合成配置各 124 项通过，ARM release 检查通过。AutoFree 在复核 WAV 和对应 DRI2 后，将原 156 字节索引与 `DRR1`、前 160 字节的 SHA-256 一起写入临时文件，同步、关闭、替换、读回核对成功才删除 WAV。链摘要仍使用原 DRI2。凭据用于检测意外丢失或损坏，不能鉴别恶意篡改。旧版已回收且没有凭据的记录会阻止完整同步，保留索引供人工核对。

`r4b/green-receipt.log` 使用 .179 合成对端、显式开启 AutoFree 和实际 AstroBox-NG 宿主。分别移除三段中的 `2.wav` 和 `3.wav`，均得到 LIST 错误 8、零下载，其余源文件和配置逐字节不变。恢复原件后宿主退出 0，3 段共 960 帧与源文件一致，插件重载通过。再次冷启动，插件显示 `Up to date`，宿主数据目录中未发现 WAV，手环录音目录中未发现 WAV 或 `reclaim.tmp`。三个 192 字节索引、End 和配置均通过独立读回。该轮列表为空，宿主配置仍要求至少三段，实际退出码为 1。未保存完整错误输出，无法确认退出的唯一原因。四轮均已关机。

### 非空检查点缺少音频

`round4/missing-red-watch.log` 复现旧版将已确认 4 字节 PCM 的检查点当作空段关闭。修复后手环默认 120 项和 ARM release 检查通过。`round4/missing-mirage2.log` 在 .179 正式模块（120480 字节）中装入已校验的首段和第二段 DRS1，省去 `open.tmp` 和 `2.wav`。首次启动显示恢复错误，原 80 字节检查点保存为 `1.bad`，没有虚构 End。再次启动后手动录停得到 57,920 帧，归档首段 77,440 帧、索引和隔离检查点逐字节未变。已关机。此项模拟的是文件缺失，无法恢复已丢失的采样。

本节记录独立 Mirage 库中的合成音频。正式模块、探针和合成对端的结果各自适用于对应构建。

| 场景 | 本次观察 | 证据入口 |
| --- | --- | --- |
| 正式模块九步复测（手环 `23f317b`，120,328 字节） | 独立构建的 ELF 与模拟器安装包中的 ELF 逐字节一致。九步全部通过。关机后读回七个不同会话，十份 WAV 共 663,042 帧，每个会话内逐帧连续。五条 DRI2 链完整，另两个注入样本仍分别缺少 End 或保留 513 字节坏索引。录音中关闭模拟器时 `open.tmp` 为 100,824 字节，重启恢复 50,390 帧，连同未变的首段共 181,440 帧。界面显示 `Recovered tail` 和 `Record`，未自动开录。正式模块拒绝导出。此场景未模拟物理断电。 | [正式模块验证](antibrick/verify_antibrick.py)及[索引校验](verify_index.py) |
| 满批次后的坏索引（手环 `31ef02c` → `23f317b`） | 用实录的模拟 PCM 切出 32 段，每段 320 帧，重建连续 DRI2 链，随后把第 33 条 End 换成 513 字节故障样本。开启回收时，旧版传完 32 段后报告成功并清空该归档，坏索引也被移除。修复后同一输入在 LIST 返回错误 8，宿主未下载 WAV。关机后 32 个 WAV、33 条索引、时间文件及 `0x06` 配置均与同步前逐字节相同。主机回归另覆盖了未索引的活动 `33.wav`。 | [手环扫描](../../daily_record/src/sender.rs)及[宿主联调](sync_reclaim/verify_sync_reclaim.py)附加故障注入 |
| 跨批保留（手环 `23f317b`） | 在独立副本里恢复正常链并扩展到 35 段。配置为 `0x01`，关闭回收。真实 AstroBox-NG 宿主跨批同步、持久化及重载通过。按序合并的 11,200 帧与原始模拟 PCM 相同，逐段时间戳和 SHA-256 一致。关机后 35 份 WAV、36 条索引及时间文件共 72 个归档文件与配置均未改变。 | [同步回收验证](sync_reclaim/verify_sync_reclaim.py)及附加保留模式对照 |
| 正式模块九步复测（手环 `31ef02c`，120,288 字节） | 九步通过。中断重启后首段 131,050 帧不变，恢复检查点中的 53,910 帧，合计 184,960 帧，未自动开录。关机后另读回七会话共十个 WAV，均逐帧连续。五条 DRI2 链完整，另两个故障样本分别保留缺失 End 和 513 字节坏索引。冲突恢复的两段共 59,522 帧，冲突原件与恢复尾段相差一位。 | [正式模块验证](antibrick/verify_antibrick.py) |
| 归档末尾损坏与恢复对照（手环 `31ef02c`） | 将正常会话和另一会话的 513 字节损坏 End 样本并置。开启回收后 LIST 返回错误 8，未下载 WAV，六个原件逐字节不变。仅恢复备份的 94 字节 End 后，两段 WAV 共 133,760 帧已写入宿主并与原件一致，但副本未附时间文件，两段首帧时间均为 0，宿主验收失败。在另一副本中一并恢复原始时间记录，宿主通过同步、重载和回收，时间及 WAV 均与对应会话一致。这个对照依赖注入前的备份。 | [真实宿主联调](sync_reclaim/verify_sync_reclaim.py)与[正式模块故障样本](antibrick/verify_antibrick.py) |
| 16 分钟熄屏探针（`06dcb46` 加本次探针改动） | 使用 `poll_drain_at`，检查最终停录结果和停录后的丢帧计数。模拟时间 960,034 ms，17,228 次回调，其中熄屏 16,372 次。86 个满段和一个尾段共 11,348,800 帧，逐帧匹配，丢弃 0 字节，缓冲峰值 1,920 字节，88 条 DRI2 连续并正常结束。按 16 kHz 折算音频为 709.3 秒，约为模拟计时的 73.9%。未触发深睡。此次采集早于 `31ef02c` 的存储修复。 | [长跑探针](longrun/src/lib.rs)和[读回校验](longrun/verify.py) |
| 归档清理和重号（手环 `31ef02c`，插件 `1e8368e`） | 使用 196,220 字节 ABP 和真实 AstroBox-NG 宿主。同步前放入只剩首条有效索引的空归档。正常同步两会话共 229,760 帧（87,680 和 142,080），三段 WAV 逐帧连续，摘要一致，重载可见。显式回收后无残余 WAV 或归档索引和时间文件。再把同一会话的 WAV 和两条索引复制到两个归档槽，换用空宿主目录。LIST 报错 8，未提示成功、未下载 WAV。关机后核验回收配置仍为 `0x06`，六个文件逐字节不变。 | [同步回收验证](sync_reclaim/verify_sync_reclaim.py)及附加故障注入 |
| AstroBox-NG 与合成对端（`dafe804`） | 197,472 字节 ABP。两会话分别 144,640 和 87,680 帧，共 232,320 帧。三段 WAV 逐帧连续，摘要与同步前一致，重载后可见。显式回收后无残余 WAV 或归档元数据。再写入一份无对应索引的 262,144 字节 `7.wav`，换用空宿主目录启动，界面报告 `Watch error op=2 code=8`，未报成功、未下载文件。关机后原件逐字节不变，回收仍为 `0x06`。 | [同步回收验证](sync_reclaim/verify_sync_reclaim.py)及附加故障注入 |
| 正式模块九步复测（`0481112` 手环源码） | 121,772 字节模块九步通过。录音中关闭模拟器，重启恢复 51,990 帧，连同首段共 183,040 帧，未自动开录。关机后再次检查七个不同会话，PCM 均逐帧连续。五个会话有完整 DRI2 链，其中冲突恢复的两段共 57,602 帧。另两个故障样本各保留一段可校验的 WAV，`a3` 缺少注入前移除的 End，`a4` 仍保留注入的 513 字节无效索引。该损坏归档会阻止完整同步。 | [正式模块验证](antibrick/verify_antibrick.py) |
| 恢复提示刷新（正式模块 121,772 字节） | 旧版在四次成功重录后均残留 `Recovery error`。修复版在损坏启动、短 WAV、超长索引后恢复 `Q66CN 16kHz`，冲突文件恢复后显示 `Recovered tail`。对比 212×520 截图中的副标题区域，开录前均仍显示错误，开录后与对应参考图逐像素相同。 | [界面与重录验证](antibrick/verify_antibrick.py) |
| 正式模块九步复测（`3992ea0` 手环源码） | 121,160 字节模块安装激活。损坏 WAV、513 字节索引和冲突 WAV 三轮故障后分别新录 57,600、56,960、56,320 帧。冲突的两个 WAV 仅末字节差一位，原件转存为 `4.pcm`，检查点中两帧恢复到 `a5_2.wav`，与前段共 56,962 帧，索引连续，以中断结束。另发现重录后旧的恢复错误提示未刷新。 | [正式模块验证](antibrick/verify_antibrick.py) |
| 录音中退出 Mirage | 未点击停止，直接关闭模拟器。重启后第一段 131,050 帧未变，第二段恢复检查点中的 49,750 帧，共 180,800 帧逐帧连续。`open.tmp` 恰好覆盖检查点，未出现额外字节。DRI2 以中断结束，界面显示 `Recovered tail` 和 `Record`，未自动开录。该场景不覆盖真机断电。 | [中断恢复验证](antibrick/verify_antibrick.py) |
| 正式模块五步复测（`bd0f269` 后，首轮审查修复前） | 120,108 字节模块安装激活、手动录停、会话归档、偏好重启保留、损坏文件后重录均通过。17 字节尾部转存为 `1.pcm`，重新录得 79,680 帧。正式导出保持关闭。 | [正式模块验证](antibrick/verify_antibrick.py) |
| 空间不足 | 111 个填充文件占 116,391,936 字节。余量 1,572,864 字节时已告警，封存 5 段共 655,250 帧，以 `NO_SPACE` 结束。重新启动录音被拒绝，未残留 `session.bin` 或 `open.tmp`。 | [低空间探针](lowspace/) |
| 注入睡眠和唤醒 | 同一会话先录 92,480 帧，暂停 80 个计时周期，再录 75,840 帧。两段 PCM、连续 DRI2 索引和正常 End 通过。使用注入事件，真实睡眠调度仍需单独验证。 | [睡眠探针](sleep_inject/) |
| AstroBox-NG 宿主与合成对端（手环源码同 `3cc3ab6`） | 两会话分别 158,080 和 92,160 帧，共 3 段。逐帧检查 250,240 帧，持久化 WAV 的 SHA-256 与源文件一致。插件重载后仍可见。明确开启回收后检查 `flags=0x06` 和 CRC，手表无剩余 WAV、归档索引或归档时间文件。 | [同步回收验证](sync_reclaim/verify_sync_reclaim.py) |

正式构建不启用 `mirage-test-peer`。合成同步脚本只在独立副本的 `device` 中加入该特性，并要求编译环境 `DAILY_RECORD_MIRAGE_FIXTURE=1`。正式模块缺少可验证的对端身份时拒绝导出。

主机故障测试用临时夹具串联真实 `Sender` 与 `SyncState`。在 READ 和 COMMIT 前分别推进 60,000 毫秒，确认错误 4 使本轮停止，新一轮重新申请授权，传输编号不变，请求号递增。READ 错误 5 和 COMMIT 错误 8 也通过同一重试检查。每个场景最终只提交一次。另用插件拼接代码处理前述三段已保存的合成录音，输出 500,524 字节，250,240 帧按原顺序一致，未调用原生保存对话框。

目录同步故障联合测试在同一插件进程和手环发送端中连续两次注入失败，均未发出 COMMIT。第三次同步先验证已保存文件可列举并完整导出，再发出唯一一次 COMMIT。第二、三次均未重新下载 WAV。

主机故障回归另覆盖十个手环用例和一个插件用例。清理索引中途失去写权限时，旧版会留下断链，导致下次 LIST 报错。改为从尾部清理，失败即停，分别验证了活动目录、归档和 35 条记录的跨批次重试。时间文件打不开、提前到达 EOF 或关闭失败时，停止发布本次快照或替换时间文件。重试后清单摘要和历史时间保持一致。对重复会话，手环在返回快照前检查其他目录槽，包括首批 32 段后的同号会话。插件遇到跨页重号时，修复前发出 4 次 COMMIT，修复后为 0 次。纠正列表后重试，4 段全部提交。手环默认与合成对端各 116 项、插件 77 项通过，ARM 正式模块及七个共用存储代码的探针检查通过。

配置测试从关机后的两台 Mirage 设备取回 16 字节 DRC1 文件，分别为睡眠开启 `0x01` 和明确开启回收 `0x06`。逐位翻转副本，修改前 12 字节时重新计算 CRC。旧正式模块脚本漏检 6 个标志位，旧同步脚本漏检 48 个保留位。修复后两份原件通过，两个脚本在各自场景均拒绝 128 个单比特变体。同步脚本还按四种目录输出格式复核了相同的十个文件名。

历史熄屏长跑、睡眠和中断读回用[新版索引校验器](verify_index.py)再次核对。重算单条摘要的断链、非法原因码、End 后跳号记录和全程亮屏样例均被拒绝。历史数据复核不计为新版长跑。

用 89 段历史读回复现了两种误报通过的情况。额外放入 `1024.wav`，或把第 89 段原因改成 `WRITE_ERROR` 后连同 End 重算摘要，旧脚本均接受。修复后两例都被拒绝。五组探针读回和正式模块九步测试的五个独立会话均通过。此校验只用于预期保有全部录音的连续测试会话，其中断场景均恢复了非空尾段。主动回收后的目录另行检查。

## 2026-12-12 起的历史记录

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

## Rust `recover_pcm` 跨重启未封尾段恢复与幂等重跑

[恢复探针](recovery/src/lib.rs) 直接依赖仓库的 `daily-record-core`，分两次启动验证跨重启恢复：

- **第 1 次启动（Boot 1）**：在空白目录中用 `Recorder::with_byte_budget` 封存第 1 段 `1.wav`（262,144 字节、131,050 帧），随后向第 2 段临时文件 `open.tmp` 写入 16,000 帧合成样本并额外追加 1 字节奇尾（`0xAA`）、同步后直接关闭句柄且不调用 `Recorder::stop()`，再将带魔数 `DRP1` 与 SHA-256 摘要的 64 字节已确认前缀元数据经 `prefix.tmp` 同步并原子改名为 `prefix.bin`，随后停止并关机，不执行恢复。
- **第 2 次启动（Boot 2，真实重启）**：对同一隔离设备重新 `miragectl boot`，重新加载 Canopus Supervisor（重启后自动发现并激活已启用的 `recovery179`，槽位状态 `state:9`）。模块在 `activate` 中检测到 `1.wav`、`open.tmp` 与 `prefix.bin` 后进入恢复阶段：从 `prefix.bin` 读回并校验前缀元数据（非硬编码常量），校验 `open.tmp` 实际大小满足已确认前缀长度并限制读取边界，调用 `daily_record_core::recovery::recover_pcm` 重建 `2.wav`（写入 `2.tmp`、校验大小并 `sync`、重开读回比对 SHA-256，再改名为 `2.wav`）；随后再次调用 `recover_pcm` 验证幂等重跑不重建临时文件，并对已存在的受损目标 `corrupt.wav` 验证返回 `RecoveryError::Verification` 且保留原文件。

在独立 Mirage 库与空白 .179 设备运行两轮启动流程（Boot 1 使用 `band11_smoke.py 179 --region cn --module "<Daily record 绝对路径>/q66-test/q66cn-179/recovery" --activate --keep-device`，Boot 2 对同一设备重启并重载安装器与 `e2e_services`），分别在 Boot 1 关机后导出至 `build/recovery-readback/boot1/` 跑 `verify.py --phase boot1`，以及在 Boot 2 关机后导出至 `build/recovery-readback/boot2/` 跑 `verify.py --phase boot2`。

- [两轮激活日志](recovery/run.log)。Boot 1 关机后读回仅包含 `1.wav`（262,144 B）、`open.tmp`（32,045 B）与 `prefix.bin`（64 B），无 `2.wav`、`done.bin` 或 `prefix.tmp`。
- Boot 2 关机后读回仅包含 `1.wav`（262,144 B）、`2.wav`（32,044 B）、`open.tmp`（32,045 B）、`prefix.bin`（64 B）、`corrupt.wav`（21 B）和 `done.bin`（48 B），无残留 `2.tmp`、`prefix.tmp` 或 `corrupt.tmp`。
- `1.wav`（131,050 帧）与跨重启恢复后的 `2.wav`（16,000 帧，丢弃 1 字节奇尾）逐样本与合成序列一致；`open.tmp`、`prefix.bin` 与 `corrupt.wav` 原样保留；`done.bin` 记录的帧数、丢弃字节数、幂等重跑标志（`repeat_ok=1`）、受损目标拒绝标志（`corrupt_rejected=1`）及 `2.wav` SHA-256（`8905a95ee087b5fb...`）均与主机独立校验相符。
- 分别对 Boot 1 / Boot 2 临时副本执行 12 项篡改负测（Boot 1 多余 `2.wav`、`prefix.bin` 摘要翻转、`open.tmp` 截断；Boot 2 篡改 `2.wav` 样本、截断 `open.tmp`、篡改 `prefix.bin` 魔数或摘要、修改 `corrupt.wav`、翻转 `done.bin` 的重跑/拒绝标志或 SHA-256、添加残留 `2.tmp`），[校验器](recovery/verify.py) 全部拒绝。
- 本探针验证了正常关机后跨重启的 LittleFS 持久性、Supervisor 重载激活与持久化前缀元数据恢复；尚未验证写入中强断电（无 `sync`/QEMU 强杀）、无 `O_EXCL` 下的并发建档、真实麦克风或可用空间查询。不得用于已有数据的设备。

## 固件直调麦克风采集（项目内实现，未改上游 Canopus）

从 Q66CN `4.100.179` 固件 `vela_ap.bin`（SHA-256 `307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b`，XIP 基址 `0x0C0C0000`、RO 数据别名 `0x2C0C0000`）静态逆向并定位到完整 BES AudioFlinger 采集链路与硬件输入表：

- `nuttx_audio_open`（`0x0c918a75`）、`nuttx_audio_start`（`0x0c918c61`）、`nuttx_audio_stop`（`0x0c918ca9`）、`nuttx_audio_close`（`0x0c918c0d`），内部转发至 `af_stream_open/start/stop/close`（`0x0c91bf35` / `0x0c91c169` / `0x0c91c30d` / `0x0c91c3c9`）。
- 硬件麦克风输入表 `cfg_aud_input_path_cfg`（`0x2cb05eb0`）为唯一入口：`io_path = 1`（`AUD_IO_PATH_INPUT_MIC`）、`mic_map = 0x00050007`。
- `af_thread` 全局句柄位于 `0x200f3948`，开机后已由系统初始化。

在独立 Mirage `.179` 设备运行 [mic179 探针](mic/src/lib.rs)（[运行日志](mic/run.log)），以 16 kHz / 单声道 / 16-bit / 20 ms 半缓冲 / `INT_CODEC` / `CAPTURE` 调用上述 4 个固件地址，关机后读回 `/canopus/m.mic179/mic_result.bin`：

- `af_thread=0x200a2748`（开机已就绪）、`open_ok=1`、`start_ret=0`、`stop_ret=0`、`close_ret=0`，全程无崩溃/断言且干净释放。
- `cb_count=0`（预期结果：Mirage `best1503` 模拟器未驱动 CODEC RX DMA 请求线 `0x32`，因此模拟器内不会触发 DMA 半缓冲回调；真机音频帧波形与功耗仍待真机验证）。
- 已在项目内实现 [daily_record/src/mic.rs](../../daily_record/src/mic.rs)（带目标检查、4 函数 Thumb-2 入口序言与 `cfg_aud_input_path_cfg` 运行时指纹校验、16 KiB 无锁 SPSC 环形缓冲与停录后过期回调丢弃），主机 26 项单测与 `thumbv8m` 交叉检查全部通过，未改动任何上游 Canopus 文件。

## 固件直调 `statfs("/data")` 剩余空间查询与录音闭环（项目内实现）

从 Q66CN `4.100.179` 固件定位到 NuttX `statfs`（`0x0C33_DB00`，Thumb 入口 `0x0C33_DB01`，序言 `0x41F0_E92D`，`sizeof(struct statfs) == 64`）。在独立 Mirage `.179` 设备运行 [statfs179 探针](statfs/src/lib.rs)（[运行日志](statfs/run.log)）读回 `/canopus/m.statfs179/statfs_result.bin`：

- `prologue = 0x41f0e92d`、`ret_before = 0`、`ret_after = 0`。
- `/data` 实测为 LittleFS（`f_type = 0x5941ff53`、`f_namelen = 255`、`f_bsize = 131072` = 128 KiB 块、`f_blocks = 1024` = 128 MiB 总容量、`f_bfree = f_bavail = 997` ≈ 124.6 MiB 可用）；256 KiB 单段恰好对齐 2 个 LittleFS 块。
- 已在项目内实现 [daily_record/src/fs_space.rs](../../daily_record/src/fs_space.rs)（带目标与序言校验的真实空间查询与 8 MiB 预留/2 MiB 预警/256 KiB 停录阈值）与 [daily_record/src/capture_pipeline.rs](../../daily_record/src/capture_pipeline.rs)（将 `MicCapture` 的 SPSC 缓冲与 `Recorder` + `CanopusFsSink` + `SpaceQuery` 贯通，含奇字节对齐结转、低空间安全停录与尾段封存）。`daily_record` 主机 32 项单测与 `thumbv8m` 交叉检查全部 0 警告通过。

## 正式 `daily_record` 模块生命周期、索引与恢复全链路接入及 `.179` 实测激活

在 [daily_record](../../daily_record/src/lib.rs) 中完成以下闭环集成（未改上游 Canopus）：

- [daily_record/src/heap.rs](../../daily_record/src/heap.rs)：8 KiB 对齐静态空闲链表分配器 `StaticPool`（供 `SegmentIndex` 在 `no_std` 下短时分配）。
- [daily_record/src/storage.rs](../../daily_record/src/storage.rs)：实现 Canopus FS v1 上的 `FsIndexIo`（`idx_<seq>.bin` 链式持久化索引 + `opendir`/`readdir` 穷举 `has_after`）、`FsRecoveryIo`（`open.tmp` → `<seg>.tmp` → `<seg>.wav`）、`session.bin` 检查点（80 B 带 `DRS1` 魔数与 SHA-256），以及 `activate` 时自动执行的 `recover_pending_session`（断电/重启后自动用 `recover_pcm` 封存未封尾段并提交 `SegmentIndex`）。
- [daily_record/src/lib.rs](../../daily_record/src/lib.rs)：接入 `activate` 启动恢复、50 ms 后台定时器（驱动 `CapturePipeline::poll_drain` 与每秒 `checkpoint_open`）、`canopus_mod_stop` 安全停流封尾与 `query` 状态上报；敏感传输入口（`UnverifiedBackend` / `DeviceTransport::generation() -> None`）继续保持 fail-closed。
- 验证：根 crate 45 项 + `daily_record` 34 项主机单测 + `thumbv8m` 交叉检查全部通过；使用隔离副本在 Mirage Q66CN `4.100.179` 构建并激活完整模块（[激活日志](activation/run.log)），产出 `daily_record.ko`（55,472 B）与 `daily_record.cmi`（176 B），`activate result=5`、槽位 `state:13`（常驻），正常关机。

## Mirage 模拟麦克风（`bes_codec`）与 `SIGKILL` 强断电全链路端到端验收

- **Mirage 模拟麦克风**：在 `AstralSightStudios/qemu-miwear`（`d1f71f2eb2`）与 `AstralSightStudios/Mirage`（`8721f9b`）中以 `Yulimfish` 身份新增 `bes_codec`（`@0x40300000`），按 `CODEC+0x00` 位 2 与 `CODEC+0x80` 位 1..4 使能后以 16 kHz / 10 ms 节拍驱动 `DMA0` 请求线 0。`mic179` 探针复测确认 `open_ok=1`、`start_ret=0`、`cb_count=21`、`cb_bytes=13440`、`cb_last_len=640`（[运行日志](mic/run.log)）。
- **端到端 `SIGKILL` 强断电与无损采集验证**：[e2e179](e2e/src/lib.rs) 直接链接正式 `daily_record` crate（`MicCapture` + `CapturePipeline` + `CanopusFsSink` + `Q66cn179SpaceQuery` + `recover_pending_session` + `SegmentIndex`）在 Mirage `.179` 完成 3 次启动闭环（[运行日志](e2e/run.log)）：
  - Boot 1 安装并启用模块；Boot 2 自动激活并经模拟麦克风 DMA 连续采集、封存满段后，**直接向 QEMU 发送 `SIGKILL` 强断电**；Boot 3 重启后自动触发 `recover_pending_session` 恢复未封尾段并提交 `SegmentIndex`。
  - 导出 `/canopus/m.e2e179/` 经 [verify.py](e2e/verify.py) 逐样本校验通过：6 个满 256 KiB 段（`1.wav`–`6.wav`，各 131,050 帧）+ 断电恢复的 `7.wav`（30,340 帧），**总计 816,640 帧（约 51 秒）16 kHz PCM16 零丢帧连续一致**；`idx_1.bin`–`idx_8.bin`（含 `End { REASON_INTERRUPTED }`）全部通过 `DRI2` SHA-256 链校验；`statfs` 实测可用 `125,184 KiB`；无残留 `open.tmp`/`session.bin`。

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
