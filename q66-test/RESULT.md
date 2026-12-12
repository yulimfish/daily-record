# Q66 隔离启动记录

2026-12-12：为 Daily record 准备独立 Mirage 测试库。未安装或测试 Daily record，未验证麦克风、录音、后台运行或配对传输。

- 固件来源：Mirage 公共归档 `firmware-miwear.watch.q66cn-v4.100.139-f4d62585` 的完整包 `miwear.watch.q66cn_v4.100.139_full_a02b7af5.bin`，归档公布大小 66,701,577 字节，SHA-256 `a02b7af5959e1bb98d35a5b98dca075dd0aa8a4e02ebe00b8d6f7ec1fe9a1c16`。Mirage 下载器校验 SHA-256 后成功导入；原始下载包按工具正常行为在导入后删除。
- 导入元数据确认为 `miwear.watch.q66cn`、`4.100.139`、`best1503`，设备 profile 为 `q66`。库位于本目录 `library/`，固件和新建存储均在其中。
- 使用现有 Mirage `miragectl` 与 QEMU 11.1.2 创建未绑定、无 shell 注入的新设备 `Daily-Q66`；QEMU 日志确认 q66 / best1503，并加载该库内的新存储镜像。
- `miragectl boot` 成功，30 秒后 `screenshot` 取得 212×520 的 `boot.png`；画面显示中文“设置语言”页面及三个语言选项。此结果证明到达语言设置页面，未验证触摸或后续引导。
- 已通过 `miragectl shutdown` 正常关停，设备列表显示 Shut Down，启动的 QEMU PID 已不存在。

证据：`boot.png`、`library/Firmwares/miwear.watch.q66cn_v4.100.139_full_a02b7af5/firmware.json`、`library/archive-cache.json` 和该设备的 `Logs/`。日志与设备文件可能包含生成的测试身份，保留在本地。
