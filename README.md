# 小舟保险库（XVault）

**把文件加密后再存进自己磁盘的本地保险库。** 文件内容、文件名、目录结构、设置全部加密存放在你自己的磁盘上；
没有服务器，没有账号，不联网。

纯 Rust + egui 自绘界面 · 单文件程序 · 无 WebView · 无运行时依赖 · MIT 许可

> **它是什么**：一个「打开时即时解密、锁上后磁盘上只有密文」的桌面保险库。
>
> **它不是什么**：不是虚拟机，不做进程隔离。导出的明文、用系统程序打开的明文由你自己负责；
> Windows 页面文件、休眠文件、崩溃转储这些系统层面的残留也管不到。完整的威胁边界见 [SECURITY.md](SECURITY.md)，
> 决定用它存什么之前请先读那几页。

---

## 界面预览

| 主界面（三栏布局） | 「移动到…」文件夹树 |
|---|---|
| ![主界面](docs/screenshots/main.png) | ![移动到](docs/screenshots/move-dialog.png) |
| **单个重命名（自动选中主干）** | **批量重命名（快捷规则 + 实时预览）** |
| ![单个重命名](docs/screenshots/rename-single.png) | ![批量重命名](docs/screenshots/rename-batch.png) |
| **重复文件（跨目录分组）** | **文件夹检查器（图标 + 文字操作条）** |
| ![重复文件](docs/screenshots/duplicates.png) | ![文件夹检查器](docs/screenshots/folder-inspector.png) |
| **设置页（左标签 / 右控件，底部固定保存栏）** | **设置页下半：密码、数据与便携、关于** |
| ![设置页](docs/screenshots/settings.png) | ![设置页下半](docs/screenshots/settings-bottom.png) |

---

## 功能一览

当前版本全部功能免费：没有内购、订阅或激活码，界面上也没有授权入口（`GATING_ENABLED = false`）。

| 模块 | 能力 |
|---|---|
| 保险库 | 创建库 / 解锁 / 空闲自动锁定 / 立即锁定；多个独立空间（同一目录各自独立内容，设置页可看总数、新建、删除多余空间）；按空间改口令；多库切换 |
| 文件管理 | 导入（拖拽、批量、整个文件夹；后台加密，带进度与取消）；**新建文件夹并立即命名**；**重命名**；**移动到…**；按序号改名（001、002…）；拖拽换目录；文件夹递归大小 |
| 重命名 | 单个：紧凑弹窗，自动选中名字主干、扩展名保留，`Enter` 确认，「加日期前缀」快捷按钮。批量：快捷规则（按序号 / 清理乱码长串 / 加日期前缀 / 清空）、查找替换、前后缀、序号、模板、逐行手改、改动高亮、冲突标红 |
| 移动到 | 可展开/收起的文件夹树（默认展开到当前所在路径）、路径筛选、弹窗内直接「＋ 新建文件夹」并自动设为目标、双击文件夹立即移入、`Enter`/`Esc`；当前所在与被移动项的子目录不可选并说明原因 |
| 预览与编辑 | 文本编辑 + 自动保存；阅读模式（txt 自动分章、目录跳转、字号调节、Markdown 轻量排版）；图片预览（缩放/拖动/复位）；视频内嵌播放；音频内嵌播放 |
| 重复文件 | 按内容指纹跨目录分组，组头写明几份副本、单份大小、可省空间；每份副本标出所在目录；单击预览，双击定位到所在文件夹 |
| 检索 | 列表筛选；全文搜索（中文按二元组切分，文件内容与文件名） |
| 回收站 | 移入回收站、恢复、彻底删除；清空回收站（带确认弹窗） |
| 导入导出 | 单文件 / 整个文件夹导出到本地，任意格式、不限次数；导出文件夹时同名目录自动让位，不覆盖已有文件 |
| 版本与备份 | 每文件版本历史与回滚、手动备份、定时备份 |
| 同步 | 实时同步（改动触发、可镜像删除，把密文镜像到同步盘）；索引目录分离（库目录只留不可改写的密文块） |
| 隐私 | 内置隐私输入法（中文不经过系统输入法，不写系统词库）；反截屏保护（Windows 10 2004+） |
| 其它 | 关于页开源组件清单；便携模式（`data` 目录） |

---

## 快速开始（Windows）

### 便携版（推荐）

把 `xvault\` 整个文件夹（或 `xvault-0.2.0-portable.zip` 解压后的文件夹）放到任意位置——本机硬盘或 U 盘都行，
双击 `xvault.exe` 即可，不需要安装，也不需要管理员权限。

```
xvault\
├─ xvault.exe              主程序（单文件，约 11.3 MB，图标与版本信息已内嵌）
├─ data\                   存在即启用便携模式：配置、日志、默认保险库都在这里
│  ├─ config.json          库路径、界面设置（首次保存设置或建库后生成，不含口令）
│  ├─ vault\               默认保险库：vault.json + blobs\（全部是密文）
│  ├─ debug.log            运行诊断日志（不含明文）
│  └─ panic.log            仅在崩溃时生成
├─ 便携版说明.txt
├─ README.md / SECURITY.md / LICENSE / THIRD-PARTY-NOTICES.md
└─ docs\screenshots\       README 里引用的界面截图
```

- 只拷走整个 `xvault` 文件夹，配置和保险库一起带走；换盘符导致旧路径失效时，启动会自动接回 `data\vault`。
- 删掉 `data\` 文件夹会退回系统目录：配置在 `%APPDATA%\com.hope02.xvault\`，
  默认库在 `%LOCALAPPDATA%\com.hope02.xvault\vault\`。
- 也可以在 设置 →「数据与便携」里查看当前目录，或点「启用便携模式」一键在程序旁创建 `data\`。

macOS / Linux 的源码路径解析相同：`dirs::config_dir()` 与 `dirs::data_local_dir()` 下的 `com.hope02.xvault`；
若程序旁有 `data` 文件夹则同样进入便携模式。

### 第一次使用

1. 启动后是锁屏页。还没有库时点「创建新保险库」，选一个库目录（便携模式下默认 `data\vault`），设置主密码（不限制复杂度，非空即可）。
2. 进入主界面后，把文件/文件夹拖进中间列表，或点工具行的「导入 ▾」。
3. 用完点左下角「立即锁定」或等空闲自动锁定。锁定/退出后磁盘上只有密文。

---

## 界面与操作速查

三栏布局：**左侧导航**（全部文件 / 图片 / 视频 / 音频 / 文档 / 重复文件 / 回收站）·
**中间文件列表** · **右侧检查器与预览**。左侧栏可收起，给正文让出宽度。

### 文件列表

- 面包屑可点击回跳，右侧 `↑` 回上一级；拖条目到文件夹、面包屑或「全部文件」上即移动（目标高亮）
- 工具行：筛选框、**新建文件夹**（建好立即进入命名）、**批量重命名**、**导入 ▾**（文件… / 文件夹…）、**排序**（名称 / 大小 / 时间 / 类型，可倒序）
- 右键任意条目：重命名（F2）、移动到…、按序号改名、解密导出、移入回收站（Delete）；文件夹还有 打开 / 在此新建子文件夹；回收站里是 恢复 / 彻底删除
- 选中后按检查器操作条：重命名 / 移动到… / 按序号改名 / 导出 / 版本 / 删除（文件夹为 打开 / 重命名 / 新建子文件夹 / 移动到… / 导出 / 删除）

### 快捷键

| 按键 | 作用 |
|---|---|
| `F2` | 重命名选中项 |
| `Delete` | 移入回收站（回收站页不生效） |
| `Enter` | 弹窗里确认（改名 / 移动）或输入法上屏 |
| `Esc` | 关闭弹窗；新建文件夹输入中先取消输入 |
| `Ctrl+K` | 打开全文搜索 |
| 空格 / ← / → | 视频、音频播放器的播放暂停与快退快进 10 秒 |

### 弹窗要点

- **移动到…**：单击选中目标 · 双击文件夹立即移入 · `Enter` 确认 · `Esc` 取消 · 「＋ 新建文件夹」建在当前选中的目标里
- **单个重命名**：打开即聚焦输入框并选中名字主干（直接打字只换名字、扩展名保留）· `Enter` 确认 ·「加日期前缀」把 `日期_原名` 填进输入框
- **批量重命名**：每条都能单独改；快捷规则只填充没有手动改过的行；整批要么全成、要么一行都不动

---

## 加密与安全设计

```
主密码 ──Argon2id(salt, m=64MiB, t=3, p=4)──► KEK
                                                │
                            ┌───────────────────┴───────────────┐
                            ▼                                   │
                    解开 keyslot（XChaCha20-Poly1305）
                            │
                            ▼
                          DEK（32 字节数据密钥）
                            │
              ┌─────────────┴─────────────┐
              ▼                           ▼
      HKDF("xvault-blob-v1")      HKDF("xvault-index-v1")
              │                           │
              ▼                           ▼
      每文件 1 MiB 分块加密        索引整体加密（含文件名与目录树）
```

- 换主密码只重新封装 DEK，不重新加密所有文件，秒级完成。
- 每个密文块用 AAD 绑定所属文件：把 A 文件的密文挪到 B 文件的位置会解密失败，而不是静默显示错误内容。
- 磁盘上没有文件名、目录名、MIME 等明文元数据；可观察到的只有密文体积。
- 解锁后的明文只在进程内存里；视频/音频播放内存解码，不写临时文件。
- 「解密导出」是明文唯一的主动落盘路径——这是设计使然（你的数据必须能拿出去），导出后请自行保管。

更多边界与细节见 [SECURITY.md](SECURITY.md)。

---

## 支持的格式

| 类型 | 说明 |
|---|---|
| 文本 | UTF-8 / GBK 容错的纯文本、Markdown、代码、CSV、日志等；超过 4 MB 只读（禁止覆盖保存） |
| 图片 | PNG / JPEG / GIF / WebP / BMP，上限 24 MB；GIF 按帧延时播放 |
| 视频 | 内嵌播放：播放/暂停、拖动、有声音；Windows 用系统 Media Foundation 解码（VP8 走内置纯 Rust 解码器），4 MB 滚动窗口按需解密，不落盘 |
| 音频 | 内嵌播放：mp3 / m4a / flac / wav 等系统能解的格式，内存解码，不落盘 |
| 文件夹 | 不内联预览；可整目录导出（逐字节还原、保留目录结构） |
| 其他 | 不内联预览，可直接导出 |

---

## 从源码构建

需要 Rust 工具链（`rust-version = 1.77`）。Windows 的 GNU 工具链（`x86_64-pc-windows-gnu`）还需要 MinGW 的
`dlltool` / `gcc` / `ld` / `windres` 在 `PATH` 里（例如 [w64devkit](https://github.com/skeeto/w64devkit)）。

```powershell
$env:PATH = "D:\software\w64devkit\w64devkit\bin;D:\software\rust\.cargo\bin;" + $env:PATH
$env:WINDRES = "D:\software\w64devkit\w64devkit\bin\windres.exe"   # 换成你机器上的路径

cargo check --tests    # 类型检查
cargo test             # 测试：核心加密库 + 界面 kittest + 隐私输入引擎
cargo build            # 调试构建
cargo build --release  # 发布构建 → target\release\xvault.exe（单文件，约 11.3 MB）
```

- exe 的图标与版本信息由 `build.rs` 调 `windres` 编进资源段；找不到 `windres` 时构建仍会成功，只是 exe 没有图标。
- kittest 界面测试会无头渲染帧并截图到 `target/kittest-*.png`。如果并行跑测试时渲染层偶发崩溃（0xC0000005），用单线程即可稳定：
  `cargo test -- --test-threads=1`。
- 发布配置：`lto = true`、`codegen-units = 1`、`opt-level = "s"`、`panic = "abort"`、`strip = true`。

---

## 项目结构

```
xvault\
├─ src\
│  ├─ main.rs            入口（崩溃日志、单实例、启动）
│  ├─ service.rs         业务编排：库/条目/搜索/同步/备份/便携目录定位
│  ├─ state.rs           AppState、Config 等共享状态
│  ├─ core\              核心加密与存储（不依赖界面）
│  │  ├─ crypto.rs       Argon2id / XChaCha20-Poly1305 / HKDF 原语
│  │  ├─ vault.rs        库容器：vault.json、keyslot、双口令
│  │  ├─ blob.rs         1 MiB 分块加解密与 AAD 校验
│  │  ├─ store.rs        索引（目录树、条目、版本、设置）与存取
│  │  ├─ search.rs       全文索引与中文二元组分词
│  │  ├─ sync.rs         实时镜像同步
│  │  ├─ backup.rs       手动/定时备份
│  │  └─ license.rs      离线授权设施（GATING_ENABLED = false，全功能免费）
│  ├─ platform\          平台相关：反截屏、输入法解绑、单实例、媒体解码
│  └─ app\               egui 界面
│     ├─ mod.rs          App 结构、顶栏、快捷键、弹窗调度
│     ├─ sidebar.rs      左侧导航
│     ├─ file_list.rs    中列列表、面包屑、工具栏、右键菜单、重复文件页
│     ├─ inspector.rs    右侧检查器：操作条 + 预览 + 文件夹视图
│     ├─ move_dialog.rs  「移动到…」文件夹树弹窗
│     ├─ rename_dialog.rs 单个/批量重命名
│     ├─ panels.rs       设置 / 版本历史 / 全文搜索侧面板
│     ├─ reader.rs       阅读模式（分章 / Markdown）
│     ├─ privacy.rs + ime_engine.rs  隐私输入法与内置拼音引擎
│     ├─ jobs.rs         后台导入/导出任务与进度条
│     ├─ widgets.rs      自绘控件、图标、确认弹窗、Toast
│     ├─ theme.rs        配色、圆角、字体
│     ├─ sort.rs         排序
│     └─ kittest_tests.rs 无头端到端界面测试
├─ assets\               图标与 Windows 资源模板（app.rc）
├─ docs\                 设计文档与截图（docs/screenshots）
├─ installer\            NSIS 安装包脚本
├─ scripts\              图标生成、许可证报告、一键打包
├─ build.rs              版本号/图标资源注入
├─ Cargo.toml / Cargo.lock
├─ LICENSE（MIT） / SECURITY.md / THIRD-PARTY-NOTICES.md / 便携版说明.txt
└─ target\               构建产物（不入库）
```

---

## 打包发布

```bash
cargo build --release
bash scripts/package.sh     # 读 Cargo.toml 版本 → 构建 → makensis 打包 → 打印 SHA256
```

需要 NSIS 3.x（`makensis` 在 `PATH` 里）。产物：`dist\小舟保险库-<版本>-安装包.exe`。
便携版直接把 `target\release\xvault.exe` 与 `LICENSE`、`README.md`、`SECURITY.md`、`THIRD-PARTY-NOTICES.md`、
`便携版说明.txt` 和一个空的 `data\` 目录放在一起，再压缩即可（`D:\software\xvault` 就是这么打的）。

---

## 许可与第三方

- 本项目以 **MIT** 许可发布，见 [LICENSE](LICENSE)。
- 第三方组件与许可声明见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)（由 `node scripts/license-report.mjs` 生成）。
- 项目刻意没有引入 GPL 系组件（没有 FFmpeg，也没有 Rime / Weasel 词库与 x264）。