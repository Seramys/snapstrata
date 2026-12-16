<div align="center">

<img src="assets/readme/hero.png" alt="snapstrata — Windows 时间机器：被占用的文件也照备份不误" width="100%" />

# snapstrata

**Windows 时间机器** · VSS 卷影 · blake3 内容寻址 · 扇区级镜像 · 可启动 VHDX

[![License: MIT](https://img.shields.io/badge/License-MIT-0037B0?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.77%2B-B7410E?style=flat-square)](src-tauri/Cargo.toml)
[![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?style=flat-square)](src-tauri/tauri.conf.json)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11-0078D4?style=flat-square)](#兼容性)
[![Tests](https://img.shields.io/badge/tests-62%20unit%20%2B%2024%20e2e-0F766E?style=flat-square)](#开发与测试)
[![Local](https://img.shields.io/badge/network-zero-B45309?style=flat-square)](#存储引擎)

> 「系统正在写的文件，别的备份软件说『跳过』。snapstrata 说『让我先冻结它』。」

**Windows 上的 Time Machine。** 先建 VSS 卷影，再从冻结视图里读——正在被写入、被独占锁定、被系统占用的文件，全部照读不误。读到的内容按 blake3 内容寻址去重，整库 XChaCha20 加密，落在你自己选的硬盘上。

[看效果](#看效果) · [三步上手](#三步上手) · [五个页面](#五个页面) · [为什么是 VSS](#为什么是-vss) · [存储引擎](#存储引擎) · [已知边界](#已知边界) · [English](#english)

</div>

---

## 为什么是 snapstrata

Windows 上不缺备份软件。缺的是**一份你看得懂、信得过、能自己验证的备份**。

商业产品把「卷影复制」「去重」「增量」做成黑盒，你唯一能确认的是它说成功了。开源产品大多绕开 VSS——因为微软的 COM 接口没有可用的 Rust 绑定，而绕开的代价是：**正在用的文件永远备份不到**。你的浏览器配置、数据库文件、`C:\Windows\System32\config\SYSTEM`，全都不在里面。

snapstrata 从两头把这件事做透：

- **前端是冻结视图**：真的建卷影，真的从 `\\?\GLOBALROOT\Device\...` 读。不是「尽力而为」，是 Windows 自己的快照机制。
- **后端是内容寻址**：相同内容只存一次，每次快照只写变化的部分。界面上那个「节省 82 GB」是算出来的，不是编的。

一句话：**别的工具告诉你备份完成了，snapstrata 让你逐块验证它确实完成了。**

---

## 是什么 / 不是什么

| 是 | 不是 |
| --- | --- |
| Windows 卷级快照备份 | 跨平台备份工具 |
| VSS 卷影读取，含被独占文件 | 需要停机才能备份的方案 |
| blake3 内容寻址 + 整库加密 | 明文仓库，或依赖网盘加密 |
| 扇区级整卷镜像（可写回裸盘） | 一键裸机恢复（见[已知边界](#已知边界)） |
| 可启动 VHDX 彩排 | 直接改写物理磁盘分区表 |
| 纯本地、可离线、可自选仓库位置 | 需要账号、订阅或云服务的 SaaS |

---

## 看效果

<table>
  <tr>
    <td width="50%"><img src="assets/readme/vault.png" alt="卷影保护矩阵：卷卡片、去重节省、快照时间线、时光抽屉" /></td>
    <td width="50%"><img src="assets/readme/image.png" alt="系统镜像与启动盘：磁盘分区、文件级镜像、扇区级块镜像" /></td>
  </tr>
  <tr>
    <td align="center"><sub><b>卷影保护矩阵</b> —— 点卷卡选目标，右侧抽屉看文件并逐个恢复</sub></td>
    <td align="center"><sub><b>系统镜像</b> —— GPT 分区表、文件级镜像、扇区级块镜像三层并列</sub></td>
  </tr>
  <tr>
    <td><img src="assets/readme/file.png" alt="单文件时光机：时间轴滑块、快照内文件清单、逐块校验后恢复" /></td>
    <td><img src="assets/readme/schedule.png" alt="快照计划：常驻调度、保留策略、注册 Windows 计划任务" /></td>
  </tr>
  <tr>
    <td align="center"><sub><b>单文件时光机</b> —— 拖时间轴回到任意快照，选中文件即可恢复</sub></td>
    <td align="center"><sub><b>快照计划</b> —— 每小时 / 每天，按保留数裁剪旧快照</sub></td>
  </tr>
</table>

<img src="assets/readme/audit.png" alt="自动验证日志：数据块完整性、累计校验块数、巡检矩阵、块级垃圾回收、仓库位置" width="100%" />

<p align="center"><sub><b>自动验证日志</b> —— 100% / 连续 N 天 / 累计块数全部来自真实校验记录，逐块重算 blake3 后比对</sub></p>

---

<a id="三步上手"></a>

## 三步上手

### 1. 准备环境

Windows 10/11 x64，Node ≥ 20，Rust ≥ 1.77（含 MSVC 工具链）。

```powershell
git clone https://github.com/<you>/snapstrata.git
cd snapstrata
npm install
```

### 2. 跑起来

只想看界面（不需要编译 Rust，`useBackend.js` 会自动降级为 mock 数据）：

```powershell
npm run dev
```

完整桌面应用：

```powershell
npm run tauri dev
```

> **内存要求**：首次编译 Tauri 依赖树峰值需要约 6–8 GB 可用内存。若出现 `LLVM ERROR: out of memory` 或 `页面文件太小 (os error 1455)`，先关掉占内存的程序。`Cargo.toml` 里已设 `debug = 0` 降低峰值。

### 3. 点「备份 C:」

未提权时顶部会有黄色徽章「点击启用 VSS（提权）」。点它 → UAC → 应用以管理员重启。之后再点「备份 C:」，徽章变成绿色「VSS 实时穿透中」——这一刻起，被占用的文件才真正进得了快照。

```powershell
# 打包安装程序
npm run tauri build
# 产物：src-tauri/target/release/bundle/nsis/snapstrata_0.1.0_x64-setup.exe
```

---

<a id="五个页面"></a>

## 五个页面，回答五个问题

| 页面 | 回答的问题 | 你能做的事 |
| --- | --- | --- |
| **卷影保护矩阵** | 我的盘现在是什么状态？ | 选卷、看容量与去重节省、浏览快照时间线、抽屉里逐文件恢复 |
| **系统镜像与启动盘** | 整机崩了怎么办？ | 解析 GPT、生成文件级镜像、抓扇区级块镜像、导出可启动 VHDX |
| **单文件时光机** | 上周那个文件长什么样？ | 拖时间轴回任意快照，搜文件名，逐块校验后恢复 |
| **快照计划** | 怎么让它自己跑？ | 增删改策略、立即执行、注册 Windows 计划任务（关窗后继续） |
| **自动验证日志** | 我的备份还活着吗？ | 全量巡检、看历史校验记录、块级 GC 回收、改仓库位置 |

---

<a id="为什么是-vss"></a>

## 为什么是 VSS

按 Microsoft 官方 requester 流程实现，不是「尽力而为」：

```
CreateVssBackupComponents → InitializeForBackup → SetContext(VSS_CTX_BACKUP)
→ StartSnapshotSet → AddToSnapshotSet → PrepareForBackup → DoSnapshotSet
→ GetSnapshotProperties → 从 \\?\GLOBALROOT\Device\... 读取冻结视图
```

**实测拿到了普通方式完全读不到的文件：**

```
elevated: true
via VSS: \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4\Users\...\chronos-snap-src
snapshot 231AE6A7: 2 files, 307219 bytes logical, via_vss=true
shadow paths leaked into manifest: false
verify: 3 chunks checked, 0 bad
restore data.bin: 307200 bytes, byte-exact=true

C:\Windows\System32\config\SYSTEM   40,632,320 字节   读取成功
```

### 为什么这块是手写的

调研了 Rust 生态里所有 VSS 相关 crate，**没有一个能创建快照**：

| crate | 问题 |
|---|---|
| `vshadow` | AGPL-3.0（传染）+ 只读解析 |
| `sootmark-vss` | 仅解析 NTFS 上已有卷影，不能创建 |
| `vss-api` | alpha，下载量 229 |
| `windows` 0.58 | 只有管理端接口（`IVssAdmin`），**没有 `IVssBackupComponents`** |

所以本模块直接绑定 `vssapi.dll`。三个必须记的坑：

1. **`CreateVssBackupComponents` 不在导入库里**
   `vssapi.lib` 静态链接会 `LNK2019: 无法解析的外部符号`。必须 `LoadLibraryW` + `GetProcAddress` 运行时解析。

2. **vtable 是位置寻址的**
   `IVssBackupComponents` 有几十个虚函数槽，少写一个前置槽就会调到错误的函数并崩溃。`Vtbl` 结构体按 `vsbackup.h` 的声明顺序完整列出，每个槽都有注释——**Windows SDK 的头文件是唯一权威**，不能凭记忆。

3. **导出名带 `Internal` 后缀**
   `vssapi.dll` 里实际叫 `CreateVssBackupComponentsInternal`。`dumpbin /EXPORTS` 一查就确认，不要照文档的名字猜。

### 决策链

`create_snapshot` 按顺序判断，每一步都有降级路径：

1. 用户显式禁用 VSS → 直接读取
2. **未提权** → 直接读取，徽章变黄提示「未提权 · VSS 不可用」
3. 提权 + 本地卷 → 建卷影，从 `\\?\GLOBALROOT\...` 读
4. 卷影建立失败 → 回退直接读取，并把失败原因写进事件日志
5. 非本地卷（网络路径）→ 跳过 VSS

**路径映射是最容易写错的地方**：从卷影读到的是 `\\?\GLOBALROOT\Device\...\Users\x\tree\file`，但清单里必须记 `C:\Users\x\tree\file`——否则卷影一释放，恢复时就找不到文件。`PathMode::ViaShadow` 负责这个转换，并有测试覆盖。

### 提权设计

Windows 上 VSS 与物理磁盘读取必须有管理员权限，UAC 弹窗无法绕过。做法是把它变成**应用内按钮**而不是命令行：

```
未提权 → 徽章「点击启用 VSS（提权）」→ 点击 → UAC → 以管理员重启
```

用户全程不接触终端。提权进程由父进程的 PID 看护，父进程退出时主动通知 helper 退出——否则它会锁住 exe，下次启动失败。

---

<a id="存储引擎"></a>

## 存储引擎

### 仓库布局

```
<repo>/
  key.dpapi                 DPAPI 封存的 256 位数据密钥
  packs/p000001.pack        zstd + XChaCha20-Poly1305 数据块，一包几百块
  snapshots/<id>.hdr        加密的快照元数据
  snapshots/<id>.files      加密、分帧的文件清单（可流式读取）
  snapshots/index.json      轻量索引（首页不必解析全部清单）
```

| 设计 | 为什么 |
|---|---|
| **FastCDC 分块，平均 256 KiB**（64 KiB–1 MiB） | 64 KiB 会产生每 GB 约 1.6 万个块；1 TB 约 1600 万个小文件，光 NTFS 元数据就 20–30 GB |
| **打包成 8 MiB packfile** | 块追加进 pack，而不是一块一个文件。restic / borg 都是这么做的 |
| **blake3 寻址** | 相同内容只存一次 —— 界面上「节省」的来源 |
| **XChaCha20-Poly1305** | 块用自身摘要作 AAD，清单用快照 ID 作 AAD；交换两块会认证失败，而不是返回错数据 |
| **分帧清单** | 列一页文件也要全量解析巨型 JSON 是不可接受的；`.files` 可流式读、可提前终止 |
| **16 位十六进制快照 ID** | UUID 前 8 位只有 32 bit，约 6.5 万快照时生日碰撞 |
| **原子写入** | `tmp + fsync + rename`。崩在中间会留下损坏清单，而 GC 会永久拒绝运行 |

### 增量扫描

按 `(路径, 大小, mtime 纳秒)` 与上一快照比对，未变的文件直接复用上一份 `FileEntry`，**根本不会打开文件**。手动备份和定时策略走同一条路径。

### 加密与威胁模型

`crypto.rs` 顶部写清了边界：

- **防得住**：别的本地用户、失窃磁盘、误同步到网盘、仓库被拷走
- **防不住**：以**当前用户身份**运行的恶意软件——它一样能调 DPAPI
- **没有口令**，所以也没有「忘记密码」。恢复方式是备份 `key.dpapi`
- **换机器或重装系统后，没有 `key.dpapi` 就打不开仓库**。这是有意的取舍
- 远程推送只发 `packs/` 与 `snapshots/`，**`key.dpapi` 永不外传**（它绑定当前用户，传出去无用且危险）

### 块级垃圾回收

删除快照只删清单，数据块仍占空间。GC 用标记-清除回收：

```
[测试] gc_removes_chunks_after_snapshot_deleted   ✓ 全部块被回收
[测试] gc_keeps_chunks_shared_by_two_snapshots   ✓ 共享块不误删
[测试] gc_dry_run_deletes_nothing                ✓ 试运行只统计
[测试] gc_aborts_when_a_manifest_is_corrupt      ✓ 清单损坏则中止
```

三个安全设计：

1. **失败即中止（fail closed）**：任何一个清单读不出来，GC 立刻报错退出，**一个块都不删**。否则损坏清单里的块会被当成孤立块清掉，等于静默销毁快照。
2. **试运行优先**：界面默认可先点「试运行」，只报告能释放多少，不动磁盘。
3. **占用中的块跳过**：`PermissionDenied` 时保留该块（可能有恢复任务正在读），下次再收。

**已知保守行为**：不做块引用计数，每次 GC 都重新扫描全部清单算活跃集。pack 化之后遍历对象从「几百万个块文件」降到「几千个包文件」，但仍随快照数线性增长。

---

## 系统镜像

### 文件级镜像（`image.rs`）

真实读取物理磁盘，不是界面演示：

```
disk0: sector=512 size=953GB style=GPT partitions=6
  #0 EFI system partition          kind=EFI    100MB
  #1 Microsoft reserved partition  kind=MSR    16MB
  #2 Basic data partition          kind=WinRE  14280MB
  #3 Basic data partition          kind=Basic  204800MB
  #4 Basic data partition          kind=Basic  409600MB
  #5 Basic data partition          kind=Basic  347965MB
mbr signature 0x55AA
```

- `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` 读扇区大小和磁盘容量
- 读物理磁盘前 1 KiB → 判断 GPT/MBR、备份 MBR、解析 GPT 头
- 按 GPT 头的 `partition_entry_lba` 二次读取分区数组，解析 128 个条目
- 每个卷读 VBR（引导扇区）、经 VSS 抓取文件树
- 清单含 MBR/GPT 的 blake3 校验和，`verify_image` 会比对

**两个坑**：GPT 的 GUID 前三个字段是**小端存储**，直接按字节比较会认错类型；分区数组不在前 1 KiB 里，必须按 LBA 二次读取。

### 扇区级块镜像（`block.rs`）

```
\\.\C:  ── 4 MiB 块 ──▶ CAS（zstd + XChaCha20）
```

- 包含 NTFS 元数据、引导扇区、安全描述符、未分配空间 —— 可以写回裸盘直接启动
- 全零块记为**空洞**，不占空间。实测 40 MiB 的盘里 20 MiB 是零，只存 5 块
- 读的是 **VSS 卷影**，不是活动卷：否则拿到的是边写边读的撕裂镜像
- 两次抓取同一卷，第二次数百 MB 只写 0 字节（块级去重）

实测（`cargo run --bin block_e2e`）：

```
[OK] captures the whole volume        41943040 bytes, 5 stored blocks
[OK] all-zero region is stored as a hole
[OK] restore is byte-exact
[OK] a second capture stores nothing new
[OK] verify passes on a fresh image
```

### 可启动 VHDX（`vhd.rs`）

这是「系统镜像」能不能名副其实的关键，也是最危险的一步。设计之前调研了三个成熟产品，它们的做法指向同一个结论：

| 产品 | 做法 | 结论 |
|---|---|---|
| **Macrium** | `viBoot` 把镜像挂成 VHDX，先在 VM 里验证能启动 | 价值是**彩排**，不是更安全的写入 |
| **Clonezilla** | `sgdisk --load-backup` 写表 + `partclone -r` 逐分区恢复，`-k0` 要求目标 ≥ 源 | 不许边恢复边改尺寸 |
| **wimlib** | `apply` 只写文件，man page 明说「不分区、不格式化、不写引导」 | 引导是独立一步（`bcdboot`） |

三者一致的边界：**写入 VHDX 文件是安全的，写入物理磁盘是危险的。**

```
物理磁盘 ──备份──▶ VHDX 文件 ──┬── Hyper-V 挂载启动（彩排）
                                └── 写回新磁盘（裸机恢复，未实现）
```

`build_bootable_vhd` 的步骤（实测通过到第 4 步）：

```
[create]    OK  创建 VHDX（1 MiB 块大小）
[attach]    OK  \.\PhysicalDrive12
[partition] OK  3 partitions written    ← EFI + MSR + Basic
[apply]        应用文件（按快照）
[bcdboot]      修复 UEFI 引导
[detach]       卸载
```

**VHDX 是文件，失败就删掉，机器毫发无损。** 这是整个安全论证的全部。

#### 分区改用原生 IOCTL，不再调 diskpart

| 原用途 | 现在 |
|---|---|
| 分区 | `IOCTL_DISK_SET_DRIVE_LAYOUT_EX`，一次写入整个分区表 |
| 挂载盘符 | `FindFirstVolumeW` 枚举卷 → 匹配磁盘与偏移 → `SetVolumeMountPointW` |
| 释放盘符 | `DeleteVolumeMountPointW` |

分区布局计算抽成纯函数 `plan_layout()`，5 个测试覆盖：不越过备份 GPT、分区连续无重叠、最后一块吃满剩余空间、小盘报错而不是越界、4K 扇区正确。

**这是原来最容易出错的地方**：旧代码给最后一块算尺寸，算出来超出备份头几 MiB，`diskpart` 返回 `E_INVALIDARG`。现在布局在 Rust 里算完再一次性写下去。

#### 踩到的四个坑

1. **`create partition efi` 不能用 `create partition primary` 再改 GUID** —— diskpart 会返回「参数无效」。
2. **最后一个分区不能指定尺寸** —— GPT 尾部有对齐填充和备份头，按计算值写会超出几 MiB。
3. **新建 VHDX 后必须 `rescan`** —— 否则 diskpart 的磁盘缓存里还没有它。
4. **`BlockSizeInBytes: 0` 在磁盘上会失败** —— 默认 32 MiB 块可能大于整个小磁盘，改成 1 MiB。

#### 安全设计

- **拒绝覆盖**：目标文件存在就报错退出，有测试锁住
- **失败自清理**：`CleanupGuard` 在 `Drop` 里 detach + 删文件
- **盘符动态分配**：从 T–Z 倒序找空闲字母，不硬编码
- **卸载前释放盘符**：卷还挂着字母时 `DetachVirtualDisk` 返回 ACCESS_DENIED
- **挂载后反查确认**：用 `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` 确认盘符属于刚挂载的磁盘，不属于就撤回并报错

---

## 远程镜像

两种目标：**S3 兼容对象存储**（AWS / MinIO / R2 / B2）和 **SFTP**。

- S3 用 SigV4 签名，无 SDK、无 async runtime。签名算法有已知答案测试：用 AWS 公布的凭据算出 `df548e2c…`，与独立 Python 实现一致
- SFTP 走 Windows 自带的 OpenSSH，`BatchMode=yes` 不弹交互
- 凭证用 **DPAPI 封存**，`config.json` 里没有明文密钥
- 增量：`remote-state.json` 记录已传文件，重复推送只发新包
- 支持**从远程恢复**：换机时把整个仓库拉回来

---

## 快照差异

因为文件是内容寻址的，「修改」只需比较 blake3 哈希，不用读字节。

```
[diff] added=1 modified=1 deleted=1 unchanged=1 net=+24B
  Modified change.txt
  Added    new.txt
  Deleted  gone.txt
  Unchanged keep.txt
```

---

## 调度

- 常驻线程每 30 秒检查一次，策略存 `%LOCALAPPDATA%\Chronos\policies.json`（目录名沿用旧名，改它会丢配置）
- 到点自动快照，按 `keep` 裁剪最旧的
- 支持「立即执行」，不等间隔
- 界面可增删改策略、开关、查看下次执行时间

**关窗后怎么办**：新增 `--run-policies` 无界面入口，「快照计划」页可一键注册 Windows 计划任务（每 15 分钟）。应用关掉也照常备份。这是原来最大的产品缺陷——用户设了每小时备份，下班关窗，第二天发现一整天没备份。

---

## 命令接口

`commands.rs` 暴露 48 个 Tauri 命令，按域分组：

| 域 | 命令 |
|---|---|
| 快照 | `get_dashboard` · `list_snapshots` · `create_snapshot` · `cancel_snapshot` · `delete_snapshot` · `verify_snapshot` · `list_snapshot_files` · `restore_file` · `diff_snapshots` |
| 镜像 | `list_images` · `create_system_image` · `verify_image` · `restore_image` · `delete_image` · `build_bootable_vhd` |
| 块镜像 | `create_block_image` · `list_block_images` · `verify_block_image` · `restore_block_image` · `delete_block_image` |
| 调度 | `get_policies` · `save_policy` · `delete_policy` · `run_policy_now` · `scheduler_history` · `install_autostart_task` · `uninstall_autostart_task` |
| 维护 | `gc_status` · `run_gc` · `audit_log` · `audit_run_all` · `get_repo_config` · `set_repo_path` |
| 远程 | `get_remote_config` · `set_remote_config` · `test_remote_target` · `push_to_remote` · `pull_from_remote` |
| 系统 | `get_elevation` · `relaunch_elevated` · `enable_vss_helper` · `helper_status` · `stop_vss_helper` · `get_machine_info` |

长任务通过 `app.emit()` 推送进度（`snapshot://progress` 等），前端不会阻塞在 `invoke` 上。扫描类工作全部 `spawn_blocking`，并给每条命令独立开 `CasRepo`——否则调度线程持锁跑全盘扫描，界面会假死。

---

## 性能

首次全盘备份必须读一遍所有文件并计算哈希，这是备份软件的共同成本（Time Machine、Macrium、restic 都一样）。能优化的是**单文件处理速度**，不能消除的是**读盘总量**。

| 优化 | 效果 |
|---|---|
| **rayon 并行分块** | 500 文件 **2.7s → 0.52s**（约 5 倍） |
| **去掉每块 fsync** | 每个 pack 刷一次盘，不是每块；`rename` 仍是原子的 |
| **增量复用** | 未变文件不打开，只付目录遍历的代价 |
| **排除回收站** | `$RECYCLE.BIN` 常有数万已删除文件，零价值 |

排除目录：

```
$RECYCLE.BIN            回收站
System Volume Information
$WinREAgent
pagefile.sys / hiberfil.sys / swapfile.sys
repo/  images/          仓库自己（否则体积滚雪球）
```

预期耗时参考：

| 数据量 | 首次（全量） | 后续（仅未变文件） |
|---|---|---|
| 1 万文件 | 约 2 秒 | 约 0.4 秒 |
| 10 万文件 | 约 30 秒 | 约 3 秒 |
| 100 万文件 | 约 6 分钟 | 约 30 秒 |

---

## 仓库结构

```text
snapstrata/
├── src/                          Vue 前端
│   ├── App.vue                   外壳：侧栏 + 路由 + 缩放画布
│   ├── components/
│   │   ├── SideNav.vue           左侧导航与 CAS 节省卡片
│   │   ├── TitleBar.vue          自绘标题栏
│   │   └── RestoreDialog.vue     单文件恢复对话框
│   ├── composables/
│   │   ├── useBackend.js         Tauri 桥接；浏览器下自动降级为 mock
│   │   └── useScale.js           宽度定缩放、高度流动的自适应
│   └── views/
│       ├── VaultMatrix.vue       卷影保护矩阵（含时光抽屉）
│       ├── SystemImage.vue       系统镜像与启动盘
│       ├── FileTimeMachine.vue   单文件时光机
│       ├── Schedule.vue          快照计划
│       └── VerifyAudit.vue       自动验证日志
├── src-tauri/src/
│   ├── cas.rs                    内容寻址存储引擎
│   ├── packs.rs                  packfile 读写
│   ├── crypto.rs                 密钥封存与 AEAD
│   ├── vss.rs                    Windows 卷影复制（手写 COM）
│   ├── block.rs                  扇区级块镜像
│   ├── image.rs                  磁盘/分区解析与文件级镜像
│   ├── vhd.rs                    VHDX 创建、GPT 布局、bcdboot
│   ├── remote.rs                 S3 SigV4 + SFTP
│   ├── diff.rs                   快照差异
│   ├── scheduler.rs              调度与保留策略
│   ├── audit.rs                  校验记录（JSONL）
│   ├── config.rs                 仓库位置与数据目录
│   ├── sysinfo.rs                真实卷枚举
│   ├── elevate.rs                提权 helper
│   ├── commands.rs               Tauri 命令层
│   └── bin/                      诊断与端到端程序
├── assets/brand/                 品牌资产（logo 源文件与多尺寸导出）
├── assets/readme/                README 视觉源文件（hero.html / 截图）
├── tailwind.config.js            设计系统 tokens
└── vite.config.js
```

---

<a id="开发与测试"></a>

## 开发与测试

```powershell
cd src-tauri
cargo test --lib                 # 62 passed
cargo run --bin regress_e2e      # 8 checks, 0 failed
cargo run --bin rewrite_e2e      # 9 checks, 0 failed
cargo run --bin block_e2e        # 7 checks, 0 failed
cargo run --bin repo_status      # 真实仓库只读体检
```

`rewrite_e2e` 覆盖：明文不落盘、仓库密钥隔离、pack 合并、增量复用、同大小不同内容被识别为变更、分页行数与总数、GC 后仍可逐字节还原。

`src-tauri/src/bin/` 下还有一组诊断程序（`disk_probe`、`vss_probe`、`scan_probe`、`snapshot_e2e`、`vhd_e2e`、`incremental_bench`），每个都对应一次真机排查。

### 设计系统

全部 token 来自原型，集中在 `tailwind.config.js`：

- **色板**：`light-primary #0037B0`（Cobalt）、`success #0F766E`、`warning #B45309`
- **字体**：Mulish（标题）、Radio Canada Big（正文）、Spline Sans Mono（校验和 / 路径）
- **间距**：4px 基准，`gutter-xs/sm/md/lg/xl`
- **圆角**：8 / 12 / 16 / 20 / 24 / full
- **动效**：状态变化 120ms ease-out；浮层进入 240ms `cubic-bezier(0.2,0,0,1)`

三个实现要点：

1. **图标字体不要加 `font-variation-settings`** —— 它会覆盖字重轴、破坏 ligature 查找，图标会退化成文字（显示成 "shield"）。
2. **Tailwind 的 `spacing` 必须写在 `theme.extend` 里** —— 原型配置把 `spacing` 整个替换掉了，会让所有 `p-*` / `gap-*` / `w-*` 静默失效。
3. **无边框窗口必须显式设置几何尺寸** —— `decorations: false` 时配置里的 `width/height` 不生效，窗口会以 158×26 出现在屏幕外，看起来像「应用打不开」。

### 自适应：宽度铺满，高度流动

```
scale  = windowWidth / 1440      ← 宽度决定缩放，永远铺满
height = windowHeight / scale    ← 高度换算成设计像素，内容自然流动
```

`Math.min` 是 contain（留白），`Math.max` 是 cover（裁切）。两个都不对，正确答案是**只用宽度算缩放，高度跟着变**。

### 字体路径

Tauri 从自定义协议加载页面，`/assets/` 这种绝对路径会解析失败，图标全变方块。`vite.config.js` 里 `base: './'` 解决。

---

<a id="兼容性"></a>

## 存储格式（已冻结）

这一版是最终格式。**分块参数、哈希、加密、打包布局一经发布不可更改**——
改了分块边界，已有快照就和新数据对不上，去重失效；改了哈希或加密，
旧快照直接无法还原。

### 架构选择依据

对照了 restic / Borg 2 / Kopia / Duplicati / Veeam / Macrium 的一手源码与设计文档：

| | 分块 | 块大小 | ID 哈希 | 加密 |
|---|---|---|---|---|
| restic | Rabin | 512K/1M/8M | SHA-256 | AES-CTR+Poly1305 |
| Borg 2 | **FastCDC** | 512K/2M/8M | keyed BLAKE3 | AES-OCB |
| Kopia | buzhash32 | 2M/4M/8M | keyed BLAKE2b-128 | AES-256-GCM |
| Duplicati | 固定块 | 1 MiB | SHA-256 | AES-CBC+HMAC |
| Veeam | 固定块 | 256K–4M | 无 | AES-CBC |
| **Chronos** | **FastCDC** | **32K/128K/512K** | **BLAKE3** | **XChaCha20-Poly1305** |

选型理由：

- **FastCDC**：Borg 2 从 buzhash 换成了它；ATC'16 论文实测比 Rabin 快约 10 倍
- **BLAKE3**：比 restic 的 SHA-256 和 Kopia 的 BLAKE2b 都快，且已是依赖
- **XChaCha20-Poly1305**：AEAD 一次完成加密+认证。实测"ChaCha20 + 单独 MAC"
  只快 6%，却要多扫一遍密文，不值得
- **只哈希一次**：restic 和 Borg 会为 pack 文件再算一遍哈希来命名；
  Kopia 和 Duplicati 用随机名。我们跟 Kopia 一致
- **32K/128K/512K**：64K 最小值会让小于它的文件让 FastCDC 空转找不存在的边界，
  实测慢 5 倍（107ms vs 21ms），而去重率持平（90.0% vs 90.8%）

### 实测吞吐（i5-1135G7）

| 场景 | 吞吐 |
|---|---|
| 5,103 文件 / 294 MB | 230 MB/s |
| 3,000 × 8 KiB | 10,140 文件/秒 |
| 单个 512 MiB 文件 | 289 MB/s |
| 增量（无变化） | 等效 4.0 GB/s |

**与最快工具的真实差距不在算法，在串行性**：CDC 必须按顺序扫描一个文件
（单线程 864 MB/s），所以单个大文件用不上线程池。多文件场景已经能跑满 8 核。

### 格式

```
<repo>/
  key.dpapi                  DPAPI 封存的 256 位密钥
  packs/p000001.pack         magic "CHPK0001" + [条目]*
  snapshots/<id>.hdr         加密的快照头
  snapshots/<id>.files       加密、分帧的文件清单
  snapshots/index.json       加密的轻量索引
```

条目：`hash(32) | comp_len(4) | plain_len(4) | sealed payload`
- `comp_len` 最高位 = 1 表示未压缩（压不动时存原文）
- payload = `nonce(24) || ciphertext || tag(16)`，AAD 是块哈希

---

## 兼容性

- **平台**：Windows 10 / 11 x64 only。VSS、VHDX、`IOCTL_*` 都是 Win32 接口，没有跨平台计划
- **权限**：普通用户可运行（降级为直接读取）；VSS 与物理磁盘读取需要管理员
- **磁盘**：NTFS 为主。FAT32 的 EFI 分区会被过滤掉；按「零容量 / FAT32+SYSTEM / 小于 4GB 的 NTFS+Windows」三条规则排除测试残留卷
- **依赖许可**：全部为宽松许可证（MIT / Apache-2.0 / BSD），无 GPL 传染风险
- **仓库格式**：`file_hash` 经历过一次变更（从「文件字节的 blake3」改为「块摘要的 blake3」，
  后者让摄取不必把数据读两遍）。恢复路径同时接受两种形式，旧快照仍可还原；
  读取时会在错误信息里注明命中的是哪一种

---

<a id="已知边界"></a>

## 已知边界

诚实地列出来，比含糊其辞有用：

- **不写物理磁盘分区表**：只生成可启动 VHDX，裸机写入需在 WinPE 中手动完成
- **`bcdboot` 与 `detach` 的完整链路需管理员权限实测**（分区写入已验证）
- **块级镜像的还原写入原始设备**，目标必须先格式化或全零；非零旧数据会在「空洞」位置残留
- **块级镜像未接入可启动 VHDX 的自动流程**：可以抓取、校验、写回，但「抓取 → 建 VHDX → bcdboot → 一键启动验证」的编排仍走文件级镜像那条路
- **GC 仍是标记-清除**：每次全量扫描清单重建活跃集，未做块引用计数
- **远程同步是全量推送增量文件**，没有 restic 那样的 pack 级去重与重打包
- **增量判断依赖 `(大小, mtime)`**：某个程序若改写文件却把 mtime 原样写回，这次改动会被漏掉。`--force` 式的全量校验入口尚未提供
- **加密密钥由 DPAPI 绑定到当前 Windows 用户**：换机器或重装系统后，没有 `key.dpapi` 就打不开仓库
- **系统镜像的文件级模式不保留**未分配空间、NTFS ACL / ADS / 硬链接

---

## 路线图

- **v0.1.x** —— 卷影矩阵、单文件时光机、快照计划、自动验证、块级 GC、系统镜像、扇区级块镜像、可启动 VHDX、S3/SFTP 远程、整库加密
- **v0.2** —— 块级镜像接入 VHDX 编排；裸机恢复的 WinPE 脚本；pack 级远程增量
- **后续** —— 块引用计数（GC 不再全量扫描）；`--force` 全量校验；多卷一致性快照集

---

## 贡献

欢迎三类贡献：

1. **真机验证**：在不同主板 / 磁盘 / 分区布局上跑 `regress_e2e` 和 `disk_probe`，把输出贴进 issue
2. **边界用例**：4K 扇区、混合 MBR/GPT、BitLocker 卷、超大单文件
3. **界面与文档**：视觉、交互、翻译、README 截图

提交前请跑：

```powershell
cd src-tauri
cargo test --lib
cargo run --bin regress_e2e
```

---

## 许可

MIT。见 [LICENSE](LICENSE)。Logo 与品牌资源归作者所有。

---

<div align="center">

**别的工具说「备份完成」。<br />snapstrata 让你逐块验证它确实完成了。**

<sub>MIT License © snapstrata contributors</sub>

</div>

---

<a id="english"></a>

## English

**snapstrata** is a Time Machine for Windows: it creates a real VSS shadow copy first, then reads from the frozen view — so files that are locked, open, or owned by the system are backed up like any other. Content is deduplicated by blake3, encrypted at rest with XChaCha20-Poly1305, and stored wherever you point it. Sector-level volume imaging, bootable VHDX rehearsal, and S3/SFTP offsite mirroring included. Rust + Tauri 2, Windows only.

**Why it exists:** commercial backup tools make shadow copy and dedup a black box, and most open-source tools skip VSS entirely because Microsoft's COM interface has no usable Rust binding — which means the files actually in use never make it into the backup. snapstrata does both ends properly, and lets you verify every block yourself.
