# bento-keychain-helper（钥匙串小助手）

Bento 用自签名证书签名，没有 Apple Team ID。macOS 钥匙串按程序的 cdhash 记录「谁可以读这个条目」，
而 Bento 每次更新 cdhash 都会变，所以每次更新后第一次读取「Bento SSH」都会弹出输入登录钥匙串密码的对话框。

这个小助手只构建、签名一次，之后每个 Bento 版本都原样带着同一个文件（Contents/MacOS/bento-keychain-helper），
它的 cdhash 永远不变：用户为它点一次「始终允许」，以后更新 Bento 不再弹窗。

## 它只做这些
- 只读/写/删一个条目：generic password，service「Bento SSH」，account `bento-ssh-vault`；不接受其他 service/account。
- 只服务启动它的 Bento：Bento 用 socketpair 作为它的 stdin/stdout，它用 `LOCAL_PEERTOKEN` 取对端的 audit token，
  要求对端就是父进程，并用 SecCode 校验对端满足
  `identifier "com.apphub.app" and certificate leaf = H"0B678E3DB041076E7D182BB2D53C387F0D6542DB"`（不依赖 Bento 的 cdhash）。
- 协议见 `src/protocol.rs`（版本 1，帧 = `BKH1` + 类型字节 + u32 长度 + 数据，数据上限 1 MiB）。数据对它是不透明字节，Bento 改数据格式不需要改它。
- 不记录任何密码；关闭 core dump；30 秒无请求、Bento 关闭连接或运行满 10 分钟即退出。

## 固定（pin）
- `bin/bento-keychain-helper`：签好名的通用二进制（x86_64 + arm64），identifier `com.apphub.keychain-helper`，
  证书「Kohlarnhin Code Signing」，hardened runtime，无时间戳。
- `pin.json`：它的 sha256 和两个架构的 cdhash。Bento 启动小助手前用 SecStaticCode 校验 identifier + cdhash；
  发版 CI 校验最终 .app / DMG / 更新包里的小助手 sha256、cdhash 都与 pin.json 一致，否则失败。
- Tauri 通过 `bundle.macOS.files` 原样复制它，不会重签（Tauri 只单独签 frameworks 和 externalBin）；整个 .app 签名时不使用 --deep。

## 改版（尽量不要）
改动任何代码都会让 cdhash 变化，用户需要再点一次「始终允许」。确需改版时：
1. 修改代码，提高 Cargo.toml 的 version（协议不兼容时换新的 MAGIC）。
2. 推送到 `keychain-helper/build` 分支（或手动运行 workflow「Build keychain helper」）。
3. workflow 在 macOS 上构建、签名、冒烟测试后，把二进制和 pin.json 推到 `keychain-helper/artifact` 分支。
4. 取回这两个文件提交到 dev（`git show origin/keychain-helper/artifact:bento-keychain-helper > keychain-helper/bin/bento-keychain-helper` 等）。
