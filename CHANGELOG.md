# Changelog

The release workflow puts the section for a version at the top of that
version's GitHub release notes. Add a section here when you bump the version
in Cargo.toml.

## v0.7.0

- 新增 `gitsync update`：下载新版、验证签名、替换程序并重新启动后台服务；`--check` 只检查。
- 后台服务每天检查一次新版本，在 `gitsync status` / `info` 中提示；`config.toml` 中 `check_update = false` 可关闭。
- 终端输出加上颜色和状态标记，并按中文宽度对齐；输出到文件或设置 `NO_COLOR` 时没有颜色。
- `gitsync list` 改为表格，并为每个目录编号，`start`、`stop`、`remove`、`link`、`unlink` 可以按编号操作，在任何目录都能运行；
  `remove` 可以移除已经不存在的目录。`link`、`unlink` 只有一台机器时不用写机器名。
- `gitsync repo start` / `stop` / `remove` 简化为 `gitsync start` / `stop` / `remove`，旧写法仍然可用。
- `gitsync start` / `stop` 等同步真正启动、停下后才报告成功。
- `make install` 会让已安装的后台服务换用新版。
- 流水线构建的版本号为 `0.7.<构建号>`。
- **安全**：局域网中的其他人可以用伪造的机器名在本机执行命令（0.7.9 及更早版本），请尽快更新。
  机器名现在只能使用字母、数字和 `.`、`_`、`-`；使用 gitsync 传输时忽略 ssh 方式的公布信息。
- 不再覆盖本机被忽略的同名文件；一边开始忽略某个文件、或只有一边忽略它时，不再删除另一边的文件。
- 停止同步时等正在进行的操作完成；`gitsync resolve` 与后台同步不再同时修改文件；应用改动中途失败时退回。
- 不再移动其他工作树正在使用的分支；Windows 上提交后，未提交脚本的可执行权限不再丢失。
- 只在本机忽略（全局忽略文件或 `.git/info/exclude`）的文件，两边内容不同时各用各的，本机的改动也不再发给对方。
- 修复 `gitsync resolve`：一边是文件、另一边是同名目录时会丢掉所选的版本；在子目录中运行时结果不对。
- 修复含子模块或嵌套仓库的项目不停地来回同步；子模块只跟随提交，嵌套仓库不同步。
- 修复 Git LFS 文件的内容不在本机时，两边的文件都可能被删除；现在只写入指针，并提示运行 `git lfs pull`。
- 需要 git 2.43 或更新（`gitsync resolve` 用到）。
- 修复机器名很长（约 50 个字符以上）时，局域网中互相找不到。
- macOS 等待用户允许访问文件夹时，状态显示“等待授权”，并说明怎么处理；其他目录不再跟着卡住。
- `gitsync start` / `stop` 更快：多个目录和其他机器同时处理，Windows 上不再为此运行 PowerShell。
- 改写当前分支的提交（`git commit --amend`、`rebase`、合并提交）后，另一台自动跟随，没提交的改动会保留；
  不再一直显示“本机有新改动”或“提交不一致”。两台电脑都要更新。
- `gitsync list` 和 `gitsync status` 更快：不再重复查询 git，多个目录同时检查；分支很多时尤其明显。
- 每次同步启动 git 的次数减少约四分之三，对方更早收到改动。
- 后台同步更省：只有被忽略的文件（如构建产物）变化时不再检查整个工作区，两边都没有变化时不再重复核对。
- 修复：`.git` 中不断有写入时，定时检查会一直推迟；`debounce_ms = 0` 时占满一个 CPU 核心。
- `gitsync list` 显示本机的 IP；`gitsync status` 用表格列出各台机器的 IP、是否关联和对应的目录。
- 配对时双方互相告知 IP；以前配对的，运行一次 `gitsync address <本机 IP>`。
- 新增 `gitsync list --json`，供桌面应用（`app/`）读取。
- `gitsync start` / `stop` 不写编号时对全部目录执行；`gitsync start .` 加入并启动当前目录。
- `gitsync start` 和 `link` 在同步真正启动后才提示已开始。
- `gitsync link` 的 Windows 路径没有加引号、`\` 被终端去掉时，直接提示加上引号。
- `gitsync unpair` 立即停止与对方同步；一直不发送数据的连接不能再占住端口。

## v0.6.0

- `gitsync service` 改为 `gitsync repo start` / `stop` / `remove`，两台机器一起执行；`--local` 只影响本机。
- 不再需要单独安装：`repo start` 会自动安装、启动或更新后台服务。
- 精简帮助和输出；`gitsync status` 只显示同步状态、关联的目录和与本机不同的分支。
- 修改仓库的配置文件后自动生效，不用重新启动。

## v0.5.1

- 新增 `gitsync info`：显示本机的基本信息，取代 `id`。
- 移除 `snapshot`、`apply`、`discover`、`id` 命令；`watch`、`fetch`、`resolve`、`trust` 不再列在帮助中。

## v0.5.0

- 后台服务改为每台机器一个，管理本机所有同步目录；`gitsync service install` 每台机器只需运行一次。
  旧版为每个仓库安装的服务，会在 `service install`、`service start` 或 `link` 时自动移除。
- 新增 `gitsync link <机器名> <对方目录>` / `unlink`：记录两台机器上目录的对应关系。
- `gitsync service start` / `stop` 会让其他机器上对应的目录一起启动、停止；`--local` 只影响本机。
  停止后不再随登录自动恢复，直到再次 `start`。
- 后台服务使用 TCP 端口 7432；`config.toml` 中 `remote_control = false` 可禁止远程启动和停止。

## v0.4.4

- 新增 `~/.gitsync/config.toml` 的 `allow_hosts`：只允许列出的 IP 连接本机。

## v0.4.3

- 命令行输出、帮助、错误信息和日志改为中文。
- Windows 上新建的日志文件带 UTF-8 BOM，PowerShell 可以直接正确显示中文。

## v0.4.2

- 新增 `gitsync list`：列出已配对的机器，以及本机所有同步目录的状态。

## v0.4.1

- 修复：对方经本机代理连入时，配对会把 `127.0.0.1` 误记为对方的 IP。
- 新增 `gitsync address <机器> <IP>`，设置或修改已配对机器的 IP，无需重新配对。
- macOS 上安装后台服务时，提示需要允许访问“桌面”等受保护的文件夹。

## v0.4.0

- 自动跟随分支切换：对端切换分支后，如果本机没有未同步的改动，会自动检出同一分支
  （没有则创建）。可用 `follow_branch = false` 关闭。两台机器都需要升级到此版本。
- 支持 Tailscale：配对时记住对方 IP，局域网中发现不到时自动使用；有变化时直接通知
  对端，不依赖 mDNS。监听端口默认由仓库推导，无需配置。`pair --host` 可省略端口。
- 配置、密钥、信任列表和日志统一存放在 `~/.gitsync/`；不再读取 `.git/gitsync.toml`
  和旧的系统配置目录，从旧版本升级需要重新配对并迁移配置。
- 代码注释、命令行帮助和 README 改为中文。
- 修复与 Windows 同步时，未提交文件的可执行权限和符号链接丢失的问题。
- 新增 `scripts/build.sh`，构建 macOS（arm64）和 Windows（x64）版本，输出到 `dist/`。

## v0.3.0

### New: sync without ssh (the gitsync transport)

- Machines can now sync over gitsync's own TLS connection instead of ssh: no
  ssh server, accounts or keys to set up.
- Pair two machines once: `gitsync pair` on one prints a 6-digit code, then
  `gitsync pair <code>` on the other. After that, each machine trusts the
  other's key, and a paired machine can only read the repo.
- `gitsync id` shows this machine's key, `gitsync unpair <machine>` forgets one.
- This is now the default (`transport = "gitsync"`). To keep using ssh, set
  `transport = "ssh"` in `.git/gitsync.toml`.
- On Windows, allow incoming TCP for gitsync once (`gitsync service install`
  prints the command).
- Details: DESIGN.md, section 11.

### Other changes

- Releases are now published when a pull request that bumps the version is
  merged into main.
