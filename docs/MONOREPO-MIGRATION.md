# 单仓迁移 Runbook

> 决策：接受单仓（2026-12-05）。目标是在 `D:\lrc` 这一个仓库里同时容纳 Rust core/desktop、PICO、HarmonyOS 和协议规范。
> 原则：先提交、再迁移；用 `git subtree` 保留历史；旧仓库在验证通过前不删除。

## 0. 迁移前检查

- [ ] `D:\lrc` 工作区干净（或有明确分支/备份）
- [ ] `C:\Projects\lrc` 工作区干净（当前已是）
- [ ] `Y:\pico-desktop` 工作区干净（当前有大量 WIP，必须先提交/推送）
- [ ] 三仓各打一个 `pre-monorepo` tag
- [ ] 备份三个目录（至少复制到另一个盘）
- [ ] 把本地签名/配置文件另存：`C:\Projects\lrc\build-profile.json5`、`C:\Projects\lrc\local.properties`、`Y:\pico-desktop\local.properties`
- [ ] 确认 `git subtree` 可用：`git subtree --help`

> 注意：`git subtree` 只导入已提交内容。PICO 当前 22 个修改 + 11 个新增如果没提交，迁移后会丢在工作区之外。

## 1. 目标布局

```
D:\lrc\
├─ crates\                    # 现有 Rust workspace，不动
├─ apps\
│  ├─ pico\                   # 原 Y:\pico-desktop
│  └─ harmony\                # 原 C:\Projects\lrc
├─ spec\
│  ├─ PROTOCOL.md
│  ├─ CAPABILITIES.md
│  ├─ vectors\
│  └─ rfcs\
├─ tools\                     # 跨仓工具（fake peer、interop、release）
├─ docs\
│  ├─ COLLABORATION.md
│  ├─ MONOREPO-MIGRATION.md
│  └─ ...
├─ Cargo.toml                  # Rust workspace 根
└─ .github\workflows\
```

应用自己的 `docs/`、`tools/` 保留在 `apps/*/` 下，避免和根目录冲突；只有跨仓工具放根 `tools/`。

## 2. 提交与打 tag

在三个仓库分别执行（提交信息按实际主题拆）：

```powershell
# Rust
cd D:\lrc
git status
# 不要把 dist/ 一起提交；先确认 .gitignore 或按文件 add
git add crates docs
git commit -m "wip: linux ime/physical keys/panel display switch"
git push
git tag pre-monorepo
git push origin pre-monorepo

# Harmony
cd C:\Projects\lrc
git status   # 应为干净
git tag pre-monorepo
git push origin pre-monorepo

# PICO
cd Y:\pico-desktop
git status
# 不要无脑 git add -A：先确认 docs/screenshots、dist、build 是否要入库
git add app AGENTS.md docs
git commit -m "wip: account session, relay restore, window mode tests"
git push
git tag pre-monorepo
git push origin pre-monorepo
```

如果不想把 WIP 直接进主干，先建分支提交并推送，再在主干打 tag；但迁移必须基于已提交状态。

## 3. 在 `D:\lrc` 建迁移分支

```powershell
cd D:\lrc
git switch -c monorepo-migration
```

先补根 `.gitignore`（不要提交构建产物/本地配置）：

```gitignore
/dist/
/apps/pico/.gradle/
/apps/pico/build/
/apps/pico/local.properties
/apps/pico/.idea/
/apps/harmony/.hvigor/
/apps/harmony/.idea/
/apps/harmony/oh_modules/
/apps/harmony/entry/build/
/apps/harmony/local.properties
```

## 4. 导入 PICO

优先用 GitHub 远程，避免网络盘路径问题：

```powershell
cd D:\lrc
git subtree add --prefix apps/pico https://github.com/fzss2012/pico-desktop.git master
```

如果只想保留一个压缩提交（PICO 只有 1 个提交，影响不大）：

```powershell
git subtree add --prefix apps/pico https://github.com/fzss2012/pico-desktop.git master --squash
```

导入后检查：

```powershell
git log --oneline -- apps/pico | Select-Object -First 5
Get-ChildItem apps\pico
```

## 5. 导入 HarmonyOS

```powershell
cd D:\lrc
git subtree add --prefix apps/harmony https://github.com/fzss2012/lrc-harmony.git master
```

Harmony 有 12 个提交，建议保留历史（不要 `--squash`）。导入后确认：

```powershell
git log --oneline -- apps/harmony | Select-Object -First 10
Test-Path apps\harmony\entry\src\main\ets\net\LrcSession.ets
```

## 6. 恢复本地文件（不提交）

从旧目录复制到新目录，但不要 `git add`：

```powershell
Copy-Item C:\Projects\lrc\build-profile.json5 apps\harmony\build-profile.json5
Copy-Item C:\Projects\lrc\local.properties apps\harmony\local.properties
Copy-Item Y:\pico-desktop\local.properties apps\pico\local.properties
```

- `apps/harmony/build-profile.json5` 含本机签名材料，已在原 `.gitignore` 中；不要提交。
- `local.properties` 含 SDK 路径；不要提交。
- PICO 的 `app/libs/zstd-jni-1.5.6-8.aar` 是仓库内依赖，应该已被导入；确认存在。

## 7. 更新路径与文档

需要改的典型位置：

| 位置 | 原内容 | 改为 |
|---|---|---|
| `apps/pico/AGENTS.md` | `D:\lrc`、`Y:\pico-desktop` | 从 `apps/pico` 出发的相对路径（`../..`）或 `$env:LRC_ROOT` |
| `apps/harmony/README.md` | `D:\lrc`、`Y:\pico-desktop` | 同上 |
| `D:\lrc\README.md` | 只讲 Rust | 增加仓库结构、三端构建入口 |
| `D:\lrc\docs\*.md` | `D:\lrc\target\...` | 相对仓库根或 `$env:LRC_ROOT` |
| CI/脚本 | 假设三仓分列 | 使用 `apps/pico`、`apps/harmony` 工作目录 |

不要用 `sed` 全局替换绝对路径；逐处确认语义。应用内部文档可以保留“从仓库根运行”的命令，但路径要相对化。

## 8. 验证

在 `D:\lrc` 根目录：

```powershell
cargo test --workspace --locked

cd apps\pico
$env:JAVA_HOME = 'C:\Program Files\Microsoft\jdk-17.0.18.8-hotspot'
.\gradlew.bat testDebugUnitTest

cd ..\harmony
$env:DEVECO_SDK_HOME = 'C:\Program Files\Huawei\DevEco Studio\sdk'
$env:JAVA_HOME = 'C:\Program Files\Huawei\DevEco Studio\jbr'
& 'C:\Program Files\Huawei\DevEco Studio\tools\hvigor\bin\hvigorw.bat' --mode module -p module=entry@default -p product=default assembleHap --no-daemon
```

迁移完成的判定：

- [ ] `cargo test --workspace` 通过（`lrc-udp` 时序测试按需串行）
- [ ] `gradlew testDebugUnitTest` 91 个测试通过
- [ ] `assembleHap` 通过
- [ ] 三个入口都能从新路径启动/联调
- [ ] `git status` 只剩本地签名/配置文件
- [ ] `git log -- apps/pico`、`git log -- apps/harmony` 有历史

## 9. CI 调整

新增 `.github/workflows/ci.yml`，按路径过滤：

```yaml
name: ci
on:
  push:
    branches: [master]
  pull_request:

jobs:
  rust:
    runs-on: windows-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo test --workspace --locked
        working-directory: .

  pico:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-java@v4
        with:
          distribution: temurin
          java-version: '17'
      - uses: android-actions/setup-android@v3
      - run: ./gradlew testDebugUnitTest
        working-directory: apps/pico

  # Harmony 依赖 DevEco，建议 self-hosted Windows 或 nightly/manual
```

Rust 的 `lrc-udp` 时序测试如果仍不稳定，在 CI 中单独跑：

```powershell
cargo test -p lrc-udp -- --test-threads=1
```

## 10. 归档旧仓库

验证通过并打 `monorepo-v0.1` tag 后：

1. 在 GitHub 把 `pico-desktop`、`lrc-harmony` 设为 archived/read-only。
2. 在旧仓库 README 顶部加一行“已迁移到 fzss2012/lrc 的 apps/pico|apps/harmony”。
3. 本地旧目录保留 1–2 周，确认 IDE/脚本都切过去后再删除。
4. 更新根 README 的仓库结构图和构建命令。

## 11. 回滚

- 迁移在 `monorepo-migration` 分支进行；失败时 `git switch master` 即可，不影响原仓库。
- 不要在迁移分支上 `git reset --hard` 已有 WIP；先 `git stash` 或备份。
- 旧仓库和 `pre-monorepo` tag 是最终回滚点；验证通过前不要删除旧目录。

## 12. 迁移后第一件事

把 `spec/PROTOCOL.md`、`spec/CAPABILITIES.md`、`spec/vectors/` 建起来，并按 `COLLABORATION.md` 的 P0 顺序做：

1. 0x33–0x36 进 `crates/lrc-proto`；
2. Rust host 窗口 C1–C7；
3. `CLIENT_CAPS/HOST_CAPS`；
4. 三端 conformance + 互操作矩阵。

这样窗口/视频/能力协商都在单仓里一次改完，不再跨三个仓库同步。

## 13. 执行记录（2026-12-05）

- 迁移分支：`monorepo-migration`（基于 `master`，未合并前旧分支不动）。
- 迁移前基线：Rust `pre-monorepo`、PICO `pre-monorepo`、Harmony `pre-monorepo`。
- 导入方式：`git subtree add`，PICO 来自 `59febf8`，Harmony 来自 `f224d14`；历史保留。
- 恢复的本地文件：`apps/harmony/build-profile.json5`、`apps/harmony/local.properties`、`apps/pico/local.properties`（均被忽略，不入库）。
- 验证结果：
  - `cargo test --workspace --locked`：通过。
  - `apps/pico/gradlew testDebugUnitTest`：91/91 通过。
  - `apps/harmony` `assembleHap`：成功，生成 signed HAP。
- 额外修复：Harmony 在新路径首次全量编译时暴露 `libentry.so` 默认导入的 any/unknown 严格模式错误；已在三个调用点补显式类型，未改协议/运行时行为。
- 已合并到 `master` 并推送到 `origin/master`（提交 `8ae8cb6`），标签 `pre-monorepo`、`monorepo-v0.1` 已推送。
- 尚未完成：CI、`spec/` 骨架、旧仓库归档。
