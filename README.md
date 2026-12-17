<div align="center">

<img src="assets/readme/hero.png" alt="Snapstrata — Windows 时间机器：被占用的文件也照备份不误" width="100%" />

# Snapstrata · Windows 时间机器

**整盘快照与单文件恢复** · VSS 卷影复制 · 内容寻址去重 · 逐块校验 · 增量秒级 · 系统镜像 · 单文件安装器

<img alt="Rust" src="https://img.shields.io/badge/Rust-1.77+-DEA584?style=flat-square&logo=rust&logoColor=white">
<img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8D8?style=flat-square&logo=tauri&logoColor=white">
<img alt="Vue 3" src="https://img.shields.io/badge/Vue-3-42B883?style=flat-square&logo=vue&logoColor=white">
<img alt="Windows 10 / 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?style=flat-square&logo=windows&logoColor=white">
<img alt="FastCDC" src="https://img.shields.io/badge/chunking-FastCDC-2ea44f?style=flat-square">
<img alt="BLAKE3" src="https://img.shields.io/badge/hash-BLAKE3-2ea44f?style=flat-square">
<img alt="encrypted" src="https://img.shields.io/badge/encrypted-XChaCha20%20Poly1305-6f42c1?style=flat-square">
<img alt="MIT" src="https://img.shields.io/badge/license-MIT-3DA639?style=flat-square">

> 「Windows 自己不会替你留后路，Snapstrata 会。」

**为 Windows 打造的整盘快照与单文件恢复工具。文件被系统锁住也照备份不误，
恢复时逐块校验，任何损坏都先于写入被拦住。**

[看效果](#看效果) · [三步上手](#三步上手) · [为什么这样设计](#为什么这样设计) · [页面导览](#页面导览) · [实测数据](#实测数据) · [已知边界](#已知边界) · [路线图](#路线图) · [English](#english)

</div>

---

## 为什么是 Snapstrata

Windows 的文件随时可能消失：误删、被覆盖、勒索软件、系统更新翻车。系统还原点覆盖太粗，手动复制太慢，云盘又可能被同步软件反向污染。

Snapstrata 是一个真正的时间机器——不是「复制一份」，而是**留住每一个瞬间**：

- **被占用的文件也照备份**：通过卷影复制（VSS）读取冻结视图，正在写的数据库、被系统锁住的注册表都能进快照。
- **相同内容只存一份**：内容寻址去重，几十个快照不占几十倍的盘。
- **恢复前逐块校验**：任何损坏的块都会被拦住，绝不把坏数据写回磁盘。
- **日常备份秒级**：未变的文件直接复用上次结果，不重新读取。
- **装一次、忘掉它**：托盘常驻 + 自动快照计划 + 自动更新，装好之后不用管。

## 是什么 / 不是什么

| 是 | 不是 |
| --- | --- |
| Windows 整盘快照与单文件恢复工具 | 又一个「复制文件到另一块盘」的同步工具 |
| 基于卷影复制（VSS）读取被锁定文件 | 需要在备份前手动关掉所有程序 |
| 内容寻址去重，几十个快照共享数据块 | 每个快照都占一份完整拷贝 |
| 恢复前逐块校验哈希，坏块不落盘 | 恢复后才发现的静默损坏 |
| 快照计划 + 托盘常驻 + 自动更新 | 需要手动记得「今天该备份了」 |
| 扇区级系统镜像与可启动 VHDX | 只备份文件、不备份引导结构的「文件拷贝」 |
| 单文件安装器，默认装到非系统盘 | 需要管理员权限、需要命令行 |
| 按机器实测性能自动定档 | 一套参数应付所有硬件 |
| 裸机恢复：写物理盘 + 重建分区表 | 只能生成 VHDX、还原要进 WinPE |
| 内置 S3 / SFTP 异地镜像，按内容增量推送 | 异地备份靠手动复制 |

## 三步上手

### 1. 安装

下载 [Snapstrata-Setup.exe](../../releases/latest)，双击运行。

默认安装到第一个非系统盘的固定卷（如 `D:\Snapstrata`）。仅当前用户，不需要管理员权限。

```powershell
# 或从源码构建
npm install
npm run tauri build
```

### 2. 启用 VSS（可选，但强烈建议）

应用内点右上角「点击启用 VSS（提权）」，同意一次 UAC。

- 提权助手通过命名管道与主窗口通信，**窗口不会重启**
- 未提权也能用，但被占用的文件会被跳过

### 3. 第一次备份

首页点「备份 C:」，或「选择文件夹」只备份一个目录。设置页的「备份范围」可以限定只备份几个目录、跳过 `node_modules` 这类子目录。

- 首次备份需要读完所有文件（所有备份软件都一样）
- 之后的备份按 `(大小, 修改时间)` 跳过未变文件，**秒级完成**
- 想完全自动化：去「快照计划」建一条策略

## 看效果

五个页面 + 设置页，每个页面回答一个问题：

| 页面 | 回答的问题 |
| --- | --- |
| 卷影保护矩阵 | 这台机器有哪些盘、各自被保护到什么程度、哪些快照可以回退 |
| 系统镜像与启动盘 | 出问题时能否整盘还原，镜像是否健康，能否生成可启动 VHDX |
| 单文件时光机 | 某个文件在上周三是什么样的、被删掉的文件还在不在 |
| 快照计划 | 我不在电脑前时，它多久自动备份一次、保留几份 |
| 自动验证日志 | 我的备份现在还能不能用——每一个块都重新算过哈希 |
| 设置 | 版本、更新、仓库状态、按机器调参、备份范围、密钥轮换 |

## 为什么这样设计

### 存储：内容寻址 + 打包

数据块追加写入约 8 MiB 的 pack 文件。按 64 KiB 一块计算，1 TB 数据会产生约 1600 万个文件，仅文件系统元数据就要占用 20–30 GB——所以块要打包，而不是一块一个文件。

**分块：FastCDC，32 KiB / 128 KiB / 512 KiB，参数由实测确定：**

| 最小值 / 平均值 / 最大值 | 建立索引 | 修改后的复用率 |
| --- | --- | --- |
| 64K / 256K / 1M | 107 ms | 90.0% |
| 16K / 64K / 256K | 20 ms | 92.2% |
| **32K / 128K / 512K** | **21 ms** | **90.8%** |
| 128K / 512K / 2M | 264 ms | 90.0% |

**哈希：BLAKE3。** 块 ID 是明文的 BLAKE3 摘要；整文件哈希是对「有序块摘要」再算一次，摄取时不必把内容读两遍。

**加密：XChaCha20-Poly1305。** 每个块和每份清单都加密，密钥由 DPAPI 绑定当前用户。块的摘要作为 AAD，清单用快照 ID——交换两个块会认证失败，而不是返回错误文件的内容。

### 一致性：VSS + 提权助手

卷影复制按 Microsoft 官方 requester 流程实现。现有 Rust 生态没有能创建卷影的库，所以直接绑定 `vssapi.dll`。

提权助手是独立进程：主窗口永远不重启，助手只暴露「给指定卷建卷影」一个操作，且有父进程守护——应用退出它立刻结束，不会留下孤儿进程。

### 增量：三层判定

按顺序判三件事，任一不通过就重读该文件：

1. **`(路径, 大小, mtime 纳秒)`** — 三项全等才进入下一步。用纳秒而不是秒：同一秒内改两次若被漏掉，等于静默丢数据。
2. **NTFS 文件索引** — 写临时文件再改名覆盖，大小和 mtime 可以原样保留，但文件索引会变。
3. **USN 变更日志** — 原地改写、大小不变、时间戳又被改回去时，前两项都看不出来。NTFS 的变更日志不受元数据影响：写入就会留下一条记录，记录号比上次快照新即说明文件被动过。

第 3 层需要管理员权限（读取卷的变更日志）；没有权限时自动退回前两层，精度下降但不会出错。日志在非系统盘上常常未启用，程序会在有权限时自动创建。

这三层合起来覆盖了 Windows 上所有能观察到的"文件变了"信号——包括 Borg 在 Windows 上靠 inode 抓到的那一类。

### 恢复：坏块不落盘

逐块校验哈希，再验证整文件哈希，任何不匹配立即报错。单文件恢复流式读取，不解析整份清单。

## 实测数据

测试机：i5-1135G7 / Windows 11

| 场景 | 结果 |
| --- | --- |
| 5,103 个文件 / 294 MB | 230 MB/s |
| 3,000 × 8 KiB | 10,140 文件/秒 |
| 单个 512 MiB 文件 | 289 MB/s |
| 增量（无变化） | 等效 4.0 GB/s |
| 恢复验证 | 229,737 个文件 / 8.89 GB，0 失败 |

单个大文件的吞吐受限于分块必须按顺序扫描，无法并行；多文件场景可以使用全部核心。

## 按机器调参

存储格式冻结，但三个运行时参数按机器实测决定：**zstd 级别、并行线程、pack 大小**。

判断依据不是 CPU 型号，而是本机实测的 zstd-1 / zstd-3 吞吐（启动时跑一次 200 ms 的基准，数据是一半文本一半不可压缩字节——真实备份的混合比例）。分三档：

| 档位 | 条件 | zstd | 线程 | pack |
|---|---|---|---|---|
| 低配 | 核数 <6，或内存 <8 GB，或 zstd-3 <90 MB/s | 1 | min(核,4) | 4 MiB |
| 均衡 | 核数 ≥6，内存 ≥8 GB，zstd-3 ≥90 MB/s | 2 | 全部核 | 8 MiB |
| 高性能 | 核数 ≥8，内存 ≥16 GB，zstd-3 ≥200 MB/s | 3 | 全部核 | 16 MiB |

90 MB/s 这条线是有依据的：低于它，压缩就从"流水线的一环"变成"流水线本身"。

用实测而不是型号，是因为同一颗芯片在不同功耗墙下差一个数量级——按型号拍的阈值会把低功耗笔记本误判成低端机。设置页里能看到实测数字和定档理由，也可以关掉智能模式手动调。

分块大小、哈希、加密属于存储格式，不参与调参：改了旧快照就读不出来。显卡也不参与——这条流水线（CDC / BLAKE3 / zstd / XChaCha20 / VSS）没有可用的 GPU 路径。

## 正在做

- **多仓库与仓库迁移**：把一份仓库复制到另一块盘或另一台机器，并保持增量关系
- **备份策略模板**：按「工作日每小时 / 周末全量」这类常见形态一键生成多条策略
- **扇区级镜像的增量**：目前扇区镜像每次都是完整抓取，计划只写变化块

## 已知边界

- **裸机恢复不能覆盖正在运行的系统盘**：从系统内部写它一定会成功，然后机器开不了机。目标磁盘为系统盘时会被拒绝，需在 WinPE 中执行
- 密钥由 DPAPI 绑定当前用户，迁移到其他机器需要一并带走 `key.dpapi`
- 增量的第三层（USN 变更日志）需要管理员权限；未提权时只用前两层，原地改写且还原时间戳的改动会漏掉
- 垃圾回收每次全量扫描清单，未做块引用计数
- 系统镜像是文件级拷贝，不是扇区级磁盘镜像；扇区级镜像单独提供
- 仅 Windows 目标平台

## 路线图

- 多仓库与仓库迁移工具
- 备份策略模板
- 扇区级镜像的增量抓取
- 恢复前的目标盘预检报告

## 贡献

- 先读 [src-tauri/src](src-tauri/src) 的模块注释——每个模块顶部都写了设计取舍
- 提交前跑 `cargo test` 与 `npm run build`
- Issue 里请说明系统版本与磁盘布局，便于复现

## 技术栈

Rust · Tauri 2 · Vue 3 · Tailwind · FastCDC · BLAKE3 · zstd · XChaCha20-Poly1305 · VSS

## License

MIT © Snapstrata contributors

---

## English

Snapstrata is a time machine for Windows: whole-volume snapshots and single-file recovery. Files locked by the system are still backed up, because reads go through Volume Shadow Copy. Identical content is stored once, so dozens of snapshots share the same data blocks. Restores verify every block before it is written, so corruption is caught before it lands. Unchanged files are reused without being re-read, so daily backups take seconds. A system image can be written as a bootable VHDX for rehearsal in Hyper-V. The installer is a single self-contained Tauri app that defaults to the first non-system drive.

`windows-backup` · `time-machine` · `snapshot` · `vss` · `volume-shadow-copy` · `content-addressed-storage` · `deduplication` · `blake3` · `fastcdc` · `incremental-backup` · `system-image` · `vhdx` · `bare-metal-restore` · `tauri` · `rust` · `vue` · `local-first`
