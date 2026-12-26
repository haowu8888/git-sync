# gitsync

让同一个 git 仓库在多台电脑之间实时双向同步，包括**未提交的改动**和**分支切换**。
数据在已配对的电脑之间直接加密传输，不经过任何服务器。

基于 [Rafhack/GitSync](https://github.com/Rafhack/GitSync) v0.3.0 二次开发，设计细节见 [DESIGN.md](DESIGN.md)（英文）。

## 功能

- **未提交改动同步**：修改、新增、删除文件后几秒内同步到另一台电脑，不产生提交，也不影响暂存区。`.gitignore` 忽略的文件不同步。
- **自动跟随分支切换**：一台电脑切换分支，另一台自动切到同一分支，没有则创建；未提交的改动一并带过去。
- **提交同步**：对端的新提交会让本机落后的分支自动快进；对端改写了提交（amend、rebase、合并提交）时也会跟随。
- **自动合并**：两边改了不同的行会自动合并；改了相同的行则都不动，等你选择保留哪一边。
- **局域网和 Tailscale**：在同一局域网内自动发现；不在同一局域网时，自动改用配对时记住的地址（如 Tailscale IP）。

## 构建

在 macOS 上构建，需要 [Rust](https://rustup.rs)；Windows 版本为交叉编译，还需要
`brew install llvm` 和 `cargo install cargo-xwin`。

```sh
make build                    # 构建全部，也可以只构建：make macos 或 make windows
```

| 平台 | 产物 |
|---|---|
| macOS（Apple 芯片） | `dist/macos-arm64/gitsync` |
| Windows（64 位 x86） | `dist/windows-x64/gitsync.exe` |

安装：

- macOS：`make install`（构建并安装到 `/usr/local/bin`，会要求输入密码；已安装的后台服务会自动换用新版）
- Windows：把 `gitsync.exe` 放到 `PATH` 中的任意目录，无需安装运行库。
  首次运行 `gitsync watch` 时，如果防火墙弹窗询问，请允许访问。

每台电脑都需要安装 `git`（2.43 或更新）。

## 快速开始

前提：两台电脑在同一局域网或同一 Tailscale 网络，都已克隆同一个仓库，并且**在同一个分支上**。

1. 配对（两台电脑之间只需一次，之后对所有仓库有效）。在 pc1 的仓库中运行：

   ```sh
   gitsync pair
   # 配对码：482-913
   ```

   两分钟内在 pc2 的仓库中运行：

   ```sh
   gitsync pair 482-913                       # 局域网
   gitsync pair 482-913 --host 100.101.1.2    # Tailscale：填 pc1 的 Tailscale IP
   ```

   配对码每次不同，以 pc1 打印的为准；`--host` 填 pc1 的 IP，端口可省略。

2. 两台电脑都在仓库中运行一次，开始同步（首次安装后台服务默认开启自启，已有自启设置会保留）：

   ```sh
   gitsync start .
   ```

   然后在 pc1 的仓库中，告诉它 pc2 上对应的目录：

   ```sh
   gitsync link 'D:\code\proj'     # pc2 上的完整路径；配对了多台时写成 gitsync link pc2 'D:\code\proj'
   ```

   之后在任意一边运行 `gitsync stop` 或 `gitsync start`（全部目录），或加上编号，两边会一起停止或启动。
   再添加其他仓库时，只需在一边运行 `gitsync link`。

   只想临时测试，可以不装服务，在两边各运行 `gitsync watch`（Ctrl+C 停止）。

3. 在 pc1 修改文件或切换分支，几秒后 pc2 会跟着变化。用 `gitsync status` 查看状态。

## 开机自启与本机后台同步

打开桌面端的「设置 → 通用 → 启动」，可以分别设置登录时是否打开桌面端、是否启动 CLI 后台服务。只开启 CLI 就能在后台同步。点「启动 CLI」或「关闭 CLI」可以立即控制本机后台同步。

在终端中也可以管理同一个 CLI 后台服务。

```sh
gitsync service status          # 查看运行和自启状态，可加 --json
gitsync service autostart on   # 开启自启
gitsync service autostart off  # 关闭自启
gitsync service start          # 启动本机后台同步
gitsync service stop           # 关闭本机后台同步
```

切换自启不改变当前运行状态。首次用 `service start` 启动时默认为手动模式。关闭 CLI 会保留各目录的开关和自启设置，配对电脑继续运行。再次启动时会恢复已启用目录的同步。`gitsync stop` 仍用于停用目录并通知配对电脑。

Windows、macOS 和多数 Linux 环境在用户登录时自启，runit 在用户的 runsvdir 启动时自启。

## 分支跟随规则

对端切换分支时，如果本机没有未同步的改动，就自动跟随。以下情况不会切换，`gitsync status` 会显示原因：

| 情况 | 处理方法 |
|---|---|
| 两台电脑从未同步一致过，且分支不同 | 手动把其中一台切到相同分支 |
| 本机有对端还没收到的改动，或两边同时切到了不同分支 | 手动把其中一台切到对方的分支 |
| 本机的同名分支有对端没有的提交 | 先自行合并或变基 |
| 本机有已暂存的内容，或正在 merge / rebase | 完成或取消后自动继续 |
| 对端处于游离 HEAD（例如正在 rebase） | 对端回到某个分支后自动继续 |

切换前会先保存本机快照，之前的内容可以从 `refs/gitsync/<本机名>/wip` 的历史中找回。

## 处理冲突

两边改了相同的行时，两边的文件都不会被改动：

```sh
gitsync resolve                 # 列出冲突文件
gitsync resolve --take pc1      # 冲突的行采用 pc1 的版本
gitsync resolve --keep-mine     # 冲突的行保留本机的版本
```

## 特殊文件

- **被忽略的文件**：`.gitignore` 忽略的不同步。只在一台电脑上忽略（全局忽略文件或 `.git/info/exclude`）的文件，
  两边内容不同时各用各的，这台电脑上的改动不会发给对方。
- **子模块**：只跟随提交，提交后在另一台电脑上运行 `git submodule update`。子模块内部的改动，
  以及仓库中嵌套的其他 git 仓库，需要各自运行 `gitsync link`。
- **Git LFS**：只同步指针。对方 `git push` 之后，运行 `git lfs pull` 获取内容。

## 配置

所有数据都在 `~/.gitsync/`（Windows 为 `%USERPROFILE%\.gitsync\`，可用环境变量 `GITSYNC_CONFIG_DIR` 修改）：

| 路径 | 内容 |
|---|---|
| `identity.key` | 本机密钥，请勿复制到其他电脑或泄露 |
| `trusted_peers.toml` | 已配对的电脑 |
| `folders.toml` | 本机的同步目录、是否启用，以及在其他电脑上对应的目录 |
| `config.toml` | 本机所有仓库共用的设置，可选 |
| `repos/<目录名>-<路径哈希>.toml` | 每个仓库的配置，可选 |
| `repos/<目录名>-<路径哈希>.path` | 同步过的仓库目录，供 `gitsync list` 使用 |
| `logs/` | 后台服务日志，UTF-8 编码（使用 systemd 的 Linux 写入 journal） |

`gitsync status` 会显示当前仓库配置文件的完整路径，文件需要自己创建。常用设置及默认值：

```toml
machine_id = "pc1"          # 本机名字，默认取主机名；两台电脑不能相同
follow_branch = true        # 是否跟随对端切换分支
debounce_ms = 1000          # 文件静默多久后同步
poll_interval_secs = 30     # 保底检查间隔
```

### 限制允许连接的 IP

在 `~/.gitsync/config.toml` 中设置，对本机所有仓库和配对都生效，修改后立即生效：

```toml
allow_hosts = ["100.64.0.2"]   # [] 表示不限制（默认）
```

- 只限制别人连接本机，不影响本机连接别人。只支持 IP，不支持网段。
- 文件写错时会拒绝所有连接，日志中会说明原因。
- 如果 Tailscale 地址由 Surge 等代理程序接管，连接会由它在本机转发，来源显示为 `127.0.0.1`。
  这时改为按密钥确认是哪台已配对的电脑，再核对 `gitsync address` 登记的 IP。
  配对时还不知道对方是谁，转发来的连接只靠配对码保护。

### 远程启动和停止

已配对的电脑可以启动、停止本机上与它建立了对应关系的目录，也可以新建对应关系，
但指定的目录必须是同一个仓库（第一个提交相同）。不希望这样时，在 `~/.gitsync/config.toml` 中设置：

```toml
remote_control = false
```

### Tailscale

用 Tailscale IP 配对后不需要任何配置。两台电脑在同一局域网时优先走局域网，否则走 Tailscale。

- 使用的 TCP 端口：配对为 7430；后台服务为 7432（接受启动和停止请求）；同步为 20000–29999 中的一个，由仓库决定，`gitsync watch` 启动时会显示。
  如果设置了 Tailscale ACL 或系统防火墙，需要放行。
- 同一台电脑上有同一仓库的多个克隆时，只有先启动的那个能使用默认端口，其他的需要按下面的方式指定。
- 对方的 IP 变化，或配对时提示 IP 未知（本机开着代理时会出现），运行 `gitsync address <机器名> <IP>`。
- 本机的 IP 在配对时由对方告知，显示在 `gitsync list` 和 `gitsync status` 中；不对时运行 `gitsync address <IP>`。
- 两边都要能连到对方：同步是双方各自拉取，只有单向可达时只能单向同步。

需要固定端口或手动指定地址时：

```toml
discovery = "static"

[serve]
port = 7431                 # 本机监听端口

[[peers]]
name = "pc2"                # 对端的 machine_id
url = "gitsync://10.0.0.2:7431"
```

修改配置后，后台服务会自动采用；手动运行的 `gitsync watch` 需要重新启动。

## 命令

| 命令 | 作用 |
|---|---|
| `gitsync status` | 查看当前目录的同步状态、各台机器的 IP 和对应的目录、等待原因和日志位置 |
| `gitsync list` | 列出本机和已配对的电脑及其 IP，以及本机所有同步目录，每个目录有编号；可在任何目录运行；加 `--json` 输出 JSON |
| `gitsync start` / `stop [编号…]` | 启动 / 停止同步，两台电脑一起；不写编号就是全部，`.` 是当前目录；加 `--local` 只影响本机 |
| `gitsync remove [编号…]` | 停止同步并从列表中移除，不删除文件；不写编号就是当前目录；目录已经不存在也可以移除 |
| `gitsync link [编号] [机器] <对方目录>` / `unlink [编号] [机器]` | 建立 / 取消目录的对应关系；只有一台机器时不用写机器名 |
| `gitsync info` | 本机的基本信息：版本、名称、密钥、后台服务、端口、文件位置 |
| `gitsync update` | 更新到最新版本；加 `--check` 只检查 |
| `gitsync pair [配对码]` / `unpair <机器>` | 配对 / 取消配对 |
| `gitsync address [机器] <IP>` | 设置本机的 IP；前面加上机器名则设置那台机器的 |

编号来自 `gitsync list`，可以在任何目录使用。可以写多个，`all` 表示全部：

```sh
gitsync start .        # 加入并启动当前目录
gitsync start          # 启动全部
gitsync stop 1
gitsync remove 1 2 3
gitsync link 1 'D:\code\proj'
```

终端输出带颜色：绿色正常，黄色需要留意，红色出错，青色是可以运行的命令。设置环境变量 `NO_COLOR=1` 可关闭。

彻底卸载：运行 `gitsync service uninstall` 移除后台服务，再删除程序和 `~/.gitsync/`。

## 更新

```sh
gitsync update
```

它会下载新版、验证签名、替换程序并重新启动后台服务。两台电脑都要运行。程序在 `/usr/local/bin` 等目录时，
会要求输入管理员密码。目前支持 macOS arm64 和 Windows x64。

后台服务每天检查一次新版本，有新版时在 `gitsync status` 和 `gitsync info` 中提示，不会自动安装。
不需要检查时，在 `~/.gitsync/config.toml` 中设置 `check_update = false`（旧版不认识这一项，会拒绝所有连接，因此要先更新）。

0.6 及更早的版本没有这个命令，要手动更新一次；在 Windows 上先运行 `gitsync service uninstall`，
否则 `gitsync.exe` 被占用，换好后在仓库中运行 `gitsync start .`。

## 注意事项

- 没有被 `.gitignore` 忽略的文件都会同步，请确认 `.env`、密钥等已被忽略。
- 编辑器里未保存的旧内容，之后保存时可能盖掉刚同步来的改动。
- `node_modules` 等被忽略的目录不会同步，切换分支后可能需要重新安装依赖。
- 改写当前分支的提交（`commit --amend`、`rebase` 等）后，另一台会自动跟随，那里还没提交的改动会保留，
  原来的提交可以从 `git reflog` 找回。两台电脑都要更新到支持的版本。以下情况不会跟随，两边显示“提交不一致”：
  - 另一台有对方没有的提交：先自行合并或变基；
  - 只是用 `reset` 退回到较早的提交：如果确实要撤销，在另一台的仓库中运行
    `git reset refs/gitsync-peers/<对方机器名>/heads/<分支>`，不会改动文件。
- 不同步删除分支、标签、stash 和子模块内部的改动。
- Mac 与 Windows 同步时，未提交文件的可执行权限和符号链接会保留；但在 Windows 上提交时，
  git 不会记录新文件的可执行权限，请在 Mac 上提交，或使用 `git update-index --chmod=+x`。
- macOS 上，如果仓库在“桌面”“文稿”或“下载”中，后台服务首次运行时系统会弹窗，必须点“允许”，
  否则不能同步；每次安装新版 gitsync 后可能需要重新允许。
- 移动仓库目录后，配置文件名会变化，需要一并改名；目录的对应关系也要重新 `gitsync link`。

## 开发

```sh
cargo test      # 测试使用临时仓库和临时数据目录
```

主要代码：`src/watch.rs`（守护进程）、`src/snapshot.rs`（快照）、`src/apply.rs`（应用、合并与分支跟随）、
`src/fetch.rs`（拉取）、`src/discovery.rs`（局域网发现）、`src/pair.rs` 与 `src/tls.rs`（配对与加密）、
`src/config.rs`（配置）、`src/daemon.rs`（后台服务）、`src/service.rs`（在各系统中安装后台服务）、
`src/folders.rs`（目录对应关系）、`src/control.rs`（远程启动和停止）、`src/update.rs`（更新）。

## 许可证

[Apache-2.0](LICENSE-APACHE) 或 [MIT](LICENSE-MIT)，任选其一。
