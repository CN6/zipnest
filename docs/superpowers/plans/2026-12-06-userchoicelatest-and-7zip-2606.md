# UserChoiceLatest + 7-Zip 26.06（v0.5.8）

日期：2026-12-06
状态：执行中

## 目标

1. 把随包发布的 7-Zip 引擎从 26.03 升到 26.06，修掉
   CVE-2026-125742（多卷 CAB 的 LZX 解码器堆越界写）。
2. 修复「设为默认解压软件」在 Windows 11 24H2/25H2+ 上无效的问题：
   这些系统可能只认 `UserChoiceLatest`（`HashVersion=1` 且该构建启用时），
   此时旧 `UserChoice` 写了不生效；本机 28xxx 虽报 1 但仍认旧键，所以
   最终以系统实际解析为准。

两件事同一个版本（v0.5.8）发布。

## 一、7-Zip 26.06

- 来源：官方 `7z2606-x64.exe`（GitHub `ip7z/7zip` tag `26.06`）。
- 替换 `vendor/7zip-bin/7z.dll`（26.03 → 26.06）。
- 替换 `vendor/7zip-sfx/{7z.sfx,7zCon.sfx}`（26.03 → 26.06）。
- SDK 头文件与 26.03 **逐字节一致**（只差 CRLF），无需更新，README 注明。
- 分卷兼容已在 v0.5.6 修好（`archive.rs` 的 Split 处理器保持打开），
  26.06 下 `opens_split_*` / `opens_single_volume_*` 测试已通过。

## 二、UserChoiceLatest

### 机制

- Windows 11 24H2+ 把用户选择写到
  `HKCU\...\Explorer\FileExts\.<ext>\UserChoiceLatest`（`Hash` 值 +
  `ProgId\ProgId` 子键）。
- 每个用户的开关：
  `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\SystemProtectedUserData\<SID>\AnyoneRead\AppDefaults`
  的 `HashVersion`（0/缺省 = 旧机制，1 = 新机制；>1 不支持，拒绝写入）。
- 新哈希输入 = 扩展名、SID、ProgId、`UserChoiceLatest\ProgId` 子键的
  FILETIME（取整到毫秒，hex 高/低 dword）、机器盐、`Microsoft\SQMClient\MachineId`，
  按机器类别重排后小写；再做 token 编码 + MD5 + 两路混合。
- 盐是从 `windows.storage.dll` / `shell32.dll` 里按 GUID 找到的
  「Copyright (C) Microsoft... {GUID}」字符串，运行时读取，不随包分发。

参考实现：cssxn/UserChoiceLatestHash（MIT）与 ComoEstaisAmigos/PS-SFTA
（MIT 派生）。本仓库移植哈希引擎（查找表以二进制 blob 内嵌），盐在运行时
从系统 DLL 读取。

### 落点

- 新模块 `crates/zipnest-ipc/src/user_choice_latest.rs`：
  `scheme_version`、`machine_id`、`salt_for_class`、`canonical_input`、
  `compute_hash`（token 编码 + MD5 + MixA/MixB）、`canary`（复算机器上
  已有的 `UserChoiceLatest` 条目）。
- `user_choice.rs`：
  - `claim_default_with` 在旧 `UserChoice` 写成功后，按计划写
    `UserChoiceLatest`（先写 `ProgId\ProgId`，读该子键时间戳，算哈希，
    再写父键 `Hash`/`ProgId`）。计划为 Skip 时不动新存储（它可能是
    这台机器唯一认的记录）；必须写而写失败、或系统解析不是我们时走
    undo。undo 会重新计算新存储的哈希——重建的子键时间戳已经变了，
    原来的哈希不可能再有效。
  - 写入前用 `canary` 自检：有既有条目且一条都复算不出 → 不写 Latest，
    改由写入后的系统解析判定（本机的 28xxx 就是这种：系统仍认旧键，因此成功；
    25H2 上若 Latest 才是唯一依据，解析会失败并如实报错）。
  - 写入后用 `AssocQueryStringW(ASSOCSTR_PROGID)` 读系统实际解析结果；
    不是我们就报失败（不再谎报成功）；查询本身失败则退回自检结论。
  - `recorded_handler` 先读 `UserChoiceLatest` 再读旧键。
- `shell.rs`：`WindowsRegistry::user_choice_progid` 改为先问系统实际
  解析（`AssocQueryString`），但只对确实存在用户选择记录的后缀这样判定
  ——否则 `.msi` 这类 Windows 内置处理会被误报成被别人占用。状态页/
  `blocked` 判定跟着变。
- `packaging/installer.nsi`：安装完成后的回读先读
  `UserChoiceLatest\ProgId`，再看旧键。
- 卸载/关闭关联：现有 `release_default` 同时清两处，保持。

### 策略

| HashVersion | canary | 动作 |
| --- | --- | --- |
| 0/缺省 | ok | 写 legacy + Latest（为后续启用做准备） |
| 0/缺省 | noentries | 只写 legacy（不写未经校验的新记录） |
| 0/缺省 | mismatch | 只写 legacy |
| 1 | ok | 写 legacy + Latest，并用系统解析验证 |
| 1 | noentries | 写 legacy + Latest（无参考条目，仍写），系统解析验证 |
| 1 | mismatch | 不写 Latest；写完 legacy 后用系统解析判定 |
| >1 | — | 不写 Latest；同样以系统解析为准 |

任何情况下旧 `UserChoice` 仍然写，给旧系统兜底。

### 测试

- 官方向量：canonical 输入 → `JOBZ2dl4dKM=`。
- 新引擎的 legacy 路径复算现有 8 条 Windows 自带 `UserChoice` 哈希，
  与 `user_choice_hash` 互相印证。
- 时间戳取整到毫秒、字段顺序、机器类别、盐提取（合成 UTF-16 缓冲）。
- `#[ignore]` 的实机 canary：打印 ok/mismatch/noentries。
- 归档测试与 IPC 测试全绿；clippy 无告警。

### 风险

- 未公开算法可能随 Windows 更新轮换：canary + `HashVersion` 上限 +
  系统解析验证三重闸门，宁可报失败也不谎报成功。
- 盐读取依赖 DLL 中的 GUID 字符串：读不到就拒绝写 Latest。
- 24H2 上 UCPD 对少数类型的 ACL 保护：压缩格式不在其列表；若写入被拒，
  报错而不是假装成功。

## 发布

1. 版本 0.5.8：`Cargo.toml`、`installer.nsi`、`AppxManifest.xml`、
   `README.md`、CHANGELOG；`packaging\check-versions.ps1`。
2. `cargo test --workspace` + clippy。
3. 两个 release 构建、`emit-portable.ps1`、`makensis`、portable zip、
   `update.json` + 签名。
4. 覆盖本机 `D:\ZipNest\zipnest.exe`。
5. 提交 `release: v0.5.8`，打 tag，`gh release create`，Gitee 镜像。
