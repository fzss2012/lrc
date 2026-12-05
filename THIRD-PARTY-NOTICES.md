# THIRD-PARTY-NOTICES

本仓库（lrc）自身代码以 MIT 许可发布（见 Cargo.toml 的 `license = "MIT"`）。
**以下第三方组件不在 MIT 许可范围内**，版权归各自权利人；本仓库仅在**个人自用、学习/研究**场景下内置/使用，
**禁止商用、禁止对外再分发**；如需商用或分发，必须自行取得权利人授权。

## 1. Huawei hosScrcpy 组件

| 文件 | 大小 | SHA-256 |
| --- | --- | --- |
| `tools/hos-scrcpy/hosScrcpy-1.0.20-beta.jar` | 18,862,456 B | `aec675b7bc0cf2594cea3b02756d07d6199622a18dc4cfdbdab8f9446863064e` |

- 权利人：**Huawei Technologies Co., Ltd.（华为技术有限公司）**
- 内容：Huawei hosScrcpy SDK（含设备侧 `libscrcpy_server_*.z.so`、`uitest_agent_*.so` 等投屏/输入组件，以及其 Java 客户端）。
- 来源：hnscrcpy 项目（<https://github.com/taxiao213/hnscrcpy>）随包发布的 `hosScrcpy-1.0.20-beta.jar`；
  hnscrcpy 许可证为 Apache-2.0，但其 README/THIRD-PARTY-NOTICES 明确声明**该 jar 不属 Apache-2.0**。
- 用途：本仓库「HDC 真远控」通道（`crates/lrc-hdc`）在个人设备上运行时，从该 jar 解包并推送
  `libscreen_casting.z.so` / `uitest_agent.so` 到手机 `/data/local/tmp`，经 hdc 转发实现投屏与输入。
- 约束：**仅限个人学习/研究；不得商用、不得再分发**（与 `spec/HDC-REMOTE.md` §10、面板许可提示一致）。

## 2. Huawei hdc 工具链

| 文件 | 大小 | SHA-256 |
| --- | --- | --- |
| `tools/hdc/hdc.exe` | 5,538,248 B | `c65c0863a695a0f0f7891cdd5dc3ccf914f715fc14301dc1e4cac918a65c7d86` |
| `tools/hdc/libusb_shared.dll` | 208,328 B | `a8837c35c1576dff13fadc2d407c27d65abbc440754f72d1a695db199ae95d61` |
| `tools/hdc/NOTICE.txt` | 759,898 B | 华为 DevEco Studio SDK 自带的 NOTICE 原文 |

- 权利人：**Huawei Technologies Co., Ltd.**
- 来源：DevEco Studio SDK 自带的 OpenHarmony toolchains（hdc 3.2.0d）。
- 用途：HDC 通道发现/连接 HarmonyOS 设备；`NOTICE.txt` 为其 SDK 许可声明原文，随附以保留版权信息。
- 约束：同 §1，仅限个人学习/研究，不得商用/再分发。

## 3. 其它

- hnscrcpy 协议逆向结论与我们自己的 Rust/C++ 代码不在此列（我方实现为独立编写；参考的协议说明属事实性信息）。
- 仓库内 PICO 的 `apps/pico/gradle/wrapper/gradle-wrapper.jar` 为 Gradle 官方发行物（Apache-2.0），不属上述华为组件。
