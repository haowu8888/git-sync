use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};

use gitsync::allow::Allowed;
use gitsync::apply::{self as sync, Plan, Side};
use gitsync::config::{Config, Discovery, Peer, Transport};
use gitsync::control::{self, Action, Asked};
use gitsync::daemon;
use gitsync::discovery::{repo_id, Found, Mdns, PeerEvent};
use gitsync::fetch::{fetch_peer, fetched_peer_names, remembered_peers};
use gitsync::folders::{folder_path, Folder, Folders};
use gitsync::git::Git;
use gitsync::identity::{config_dir, Identity};
use gitsync::lock::repo_lock;
use gitsync::log_file::LogFile;
use gitsync::overview::{Overview, StateText, FAILED};
use gitsync::pair;
use gitsync::service::{Service, State};
use gitsync::snapshot;
use gitsync::status::Status;
use gitsync::text::{clap_text, error_text};
use gitsync::transfer::{
    self, Direction, SendOptions, TransferConfig, TransferList, TransferStatus, TransferStore,
};
use gitsync::trust::TrustList;
use gitsync::ui::{self, bold, commands, cyan, dim, eprintln, label, println, state, title, Tone};
use gitsync::update::{self, VERSION};
use gitsync::watch;

/// 在多台电脑之间实时同步 git 仓库
#[derive(Parser)]
#[command(version = VERSION)]
struct Cli {
    /// 仓库目录，默认为当前目录
    #[arg(
        short = 'C',
        global = true,
        default_value = ".",
        hide_default_value = true,
        value_name = "目录"
    )]
    dir: PathBuf,

    /// 本机名称，代替配置文件中的名称或主机名
    #[arg(long, global = true, hide = true)]
    machine_id: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 查看当前目录的同步状态
    Status,
    /// 列出所有机器和目录，每个目录有编号
    #[command(alias = "ls")]
    List {
        /// 以 JSON 输出，供其他程序读取
        #[arg(long)]
        json: bool,
    },
    /// 开始同步（两边一起）；不写编号则启动全部，. 表示当前目录
    Start(Targets),
    /// 停止同步（两边一起）；不写编号则停止全部
    Stop(Targets),
    /// 停止并从列表中移除，不删除文件；不写编号则为当前目录
    #[command(alias = "rm", alias = "delete")]
    Remove(Targets),
    /// 关联另一台机器上的目录，并开始同步
    #[command(override_usage = "gitsync link [编号] [机器] <对方目录>")]
    Link {
        /// 对方目录要写完整路径，如 `'D:\code\proj'`（要加引号）；编号默认为当前目录；只配对了一台时可省略机器
        #[arg(required = true, num_args = 1..=3, value_name = "对方目录")]
        args: Vec<String>,
    },
    /// 取消关联
    #[command(override_usage = "gitsync unlink [编号] [机器]")]
    Unlink {
        /// 编号默认为当前目录；只关联了一台时可省略机器
        #[arg(num_args = 0..=2, value_name = "编号或机器")]
        args: Vec<String>,
    },
    /// 0.7.9 及更早版本的写法：`gitsync repo start`。
    #[command(hide = true)]
    Repo {
        #[command(subcommand)]
        action: RepoAction,
    },
    /// 查看本机信息
    Info,
    /// 更新到最新版本
    Update {
        /// 只检查，不安装
        #[arg(long)]
        check: bool,
    },
    /// 配对：一台直接运行，另一台填配对码
    Pair {
        /// 对方显示的配对码
        #[arg(value_name = "配对码")]
        code: Option<String>,
        /// 对方的 IP，不在同一局域网时填写
        #[arg(long, requires = "code", value_name = "IP")]
        host: Option<String>,
        /// 等待配对的端口，默认 7430
        #[arg(long, conflicts_with = "code", value_name = "端口")]
        port: Option<u16>,
    },
    /// 取消配对
    Unpair {
        #[arg(value_name = "机器")]
        machine: String,
    },
    /// 设置本机的 IP；前面加上机器名则设置那台机器的
    #[command(override_usage = "gitsync address [机器] <IP>")]
    Address {
        /// 本机：`gitsync address 100.101.1.2`；对方：`gitsync address <机器名> 100.101.1.3`
        #[arg(required = true, num_args = 1..=2, value_name = "IP")]
        args: Vec<String>,
    },
    /// 与已配对的机器传输文件或文件夹（支持断点续传）
    Transfer {
        #[command(subcommand)]
        action: TransferAction,
    },

    // 以下命令不在帮助中列出：后台服务、git 或自动化测试会用到，冲突时会提示使用 resolve。
    /// 查看或解决冲突
    #[command(hide = true)]
    Resolve {
        /// 冲突处采用对方的版本
        #[arg(long, value_name = "机器", conflicts_with = "keep_mine")]
        take: Option<String>,
        /// 冲突处保留本机的版本
        #[arg(long, value_name = "机器", num_args = 0..=1, default_missing_value = "")]
        keep_mine: Option<String>,
    },
    /// 安装或移除后台服务（`start` 会自动安装）
    #[command(hide = true)]
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// 在前台同步，按 Ctrl+C 停止
    #[command(hide = true)]
    Watch {
        /// 即使没有文件事件，也至少每隔这么多秒做一次快照
        /// （默认：配置中的 poll_interval_secs，否则为 30）。
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        poll_secs: Option<u64>,
        /// 文件变化后静默这么多毫秒再做快照
        /// （默认：配置中的 debounce_ms，否则为 1000）。
        #[arg(long)]
        debounce_ms: Option<u64>,
        /// 把日志写入该文件而不是终端
        /// （Windows 和 macOS 的后台服务会用到）。
        #[arg(long, value_name = "文件")]
        log_file: Option<PathBuf>,
        /// 标准输入关闭时停止；后台服务用它来停止同步。
        #[arg(long)]
        until_stdin_closes: bool,
    },
    /// 从配置中的对端拉取分支和快照；启用 mDNS 发现时，
    /// 也包括局域网中的对端（或只拉取指定的一个）。
    #[command(hide = true)]
    Fetch {
        /// 只处理这个对端（填写其名字）。
        peer: Option<String>,
    },
    /// 手动信任某台机器的密钥（在那台机器上用 `gitsync info` 查看），
    /// 用于脚本化部署。配对的效果相同，但有配对码校验。
    #[command(hide = true)]
    Trust {
        machine: String,
        fingerprint: String,
    },
    /// 后台服务运行的命令。
    #[command(hide = true)]
    Daemon {
        #[arg(long, value_name = "文件")]
        log_file: Option<PathBuf>,
        /// 代替 ~/.gitsync 的数据目录。
        #[arg(long, value_name = "目录")]
        data_dir: Option<PathBuf>,
    },
    /// `git fetch` 通过 gitsync 传输访问对端时运行的命令。
    #[command(hide = true)]
    Connect {
        machine: String,
        addr: String,
        repo: String,
        service: String,
    },
}

#[derive(clap::Args)]
struct Targets {
    /// `gitsync list` 中的编号，可以写多个；也可以写 all（全部）或 .（当前目录）
    #[arg(value_name = "编号")]
    ids: Vec<String>,
    /// 只对本机生效
    #[arg(long)]
    local: bool,
}

#[derive(Subcommand)]
enum RepoAction {
    Start(Targets),
    Stop(Targets),
    Remove(Targets),
}

#[derive(Subcommand)]
enum TransferAction {
    /// 发送一个或多个文件/文件夹到已配对的机器
    Send {
        /// 目标机器名
        #[arg(value_name = "机器")]
        machine: String,
        /// 要发送的文件或文件夹路径
        #[arg(required = true, value_name = "路径")]
        paths: Vec<PathBuf>,
        /// 指定要续传的传输 ID
        #[arg(long, value_name = "ID")]
        resume: Option<String>,
        /// 以 NDJSON 逐行输出实时进度事件
        #[arg(long)]
        json: bool,
        /// 标准输入关闭时优雅暂停（保留断点）
        #[arg(long, hide = true)]
        until_stdin_closes: bool,
    },
    /// 列出文件传输记录与接收配置
    #[command(alias = "ls")]
    List {
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 查看或修改自动接收保存目录及开关
    Config {
        /// 自动保存接收文件的目录（绝对路径）
        #[arg(long = "dir", value_name = "目录")]
        receive_dir: Option<String>,
        /// 是否允许自动接收来自已配对机器的文件
        #[arg(long, value_name = "true|false")]
        enabled: Option<bool>,
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 移除一条传输记录（未完成的接收会同时清理暂存文件）
    #[command(alias = "rm")]
    Remove {
        #[arg(value_name = "ID")]
        id: String,
    },
    /// 清除所有已完成的传输记录
    Clear,
}

#[derive(Subcommand)]
enum ServiceAction {
    /// 安装或更新
    Install,
    /// 移除，所有目录都不再同步
    Uninstall,
    /// 旧版安装的 Windows 计划任务运行的命令：保持 `gitsync watch` 运行。
    #[command(hide = true)]
    Run {
        #[arg(long, value_name = "文件")]
        log_file: PathBuf,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            ui::error(&error_text(&err));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    // 当读取方退出时（如 `gitsync status | head`）安静地退出，与其他命令行工具一致，
    // 而不是因管道断开而 panic。
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let cli = Cli::try_parse().unwrap_or_else(|err| {
        let text = clap_text(&err);
        let text = ui::help(text.trim_end());
        if err.use_stderr() {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
        std::process::exit(err.exit_code());
    });

    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "gitsync=info".into())
    };
    match &cli.command {
        Command::Watch {
            log_file: Some(path),
            ..
        }
        | Command::Daemon {
            log_file: Some(path),
            ..
        } => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(false)
            .with_writer(Mutex::new(LogFile::open(path)?))
            .init(),
        // 标准输出用于传输 git 协议，或供其他程序读取。
        Command::Connect { .. } | Command::List { json: true } | Command::Transfer { .. } => {
            tracing_subscriber::fmt()
                .with_env_filter(filter())
                .with_writer(std::io::stderr)
                .init()
        }
        Command::Service {
            action: ServiceAction::Run { log_file },
        } => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(false)
            .with_writer(gitsync::service::append_to(log_file.clone()))
            .init(),
        _ => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(ui::colors())
            .init(),
    }

    // 针对本机而不是某个仓库的命令。
    match &cli.command {
        Command::Connect {
            machine,
            addr,
            repo,
            service,
        } => {
            // git 会把它作为拉取失败的原因显示给用户。
            if let Err(err) = gitsync::connect::connect(machine, addr, repo, service) {
                eprintln!("{}", error_text(&err));
                std::process::exit(1);
            }
            return Ok(());
        }
        Command::Trust {
            machine,
            fingerprint,
        } => return trust(machine, fingerprint),
        Command::Transfer { action } => return run_transfer(action, cli.machine_id.clone()),
        Command::List { json } => {
            let config = Config {
                machine_id: cli.machine_id.clone(),
                ..Config::default()
            };
            return list(&config.machine_id_or_default()?, *json);
        }
        Command::Start(targets)
        | Command::Repo {
            action: RepoAction::Start(targets),
        } => {
            let paths = target_paths(&cli.dir, targets, Unnamed::Everything)?;
            switch(&paths, Action::Start, targets.local)?;
            if targets.ids.is_empty() {
                mention_unlisted(&cli.dir)?;
            }
            return Ok(());
        }
        Command::Stop(targets)
        | Command::Repo {
            action: RepoAction::Stop(targets),
        } => {
            let paths = target_paths(&cli.dir, targets, Unnamed::Everything)?;
            return switch(&paths, Action::Stop, targets.local);
        }
        Command::Remove(targets)
        | Command::Repo {
            action: RepoAction::Remove(targets),
        } => {
            let paths = target_paths(&cli.dir, targets, Unnamed::CurrentFolder)?;
            return each_path(&paths, |path| remove(path, targets.local));
        }
        Command::Link { args } => return link(&cli.dir, args),
        Command::Unlink { args } => return unlink(&cli.dir, args),
        Command::Update { check } => return update_program(*check),
        Command::Daemon { log_file, data_dir } => {
            if let Some(dir) = data_dir {
                // 它启动的 watch 也会继承。
                std::env::set_var("GITSYNC_CONFIG_DIR", dir);
            }
            return daemon::run(log_file.is_some());
        }
        Command::Service {
            action: ServiceAction::Uninstall,
        } => return uninstall(),
        Command::Service {
            action: ServiceAction::Install,
        } => return install_service(),
        Command::Address { args } => {
            let (ip, machine) = args.split_last().context("缺少 IP")?;
            let ip: IpAddr = ip.parse().ok().with_context(|| format!("IP {ip:?} 无效"))?;
            let [machine] = machine else {
                gitsync::address::save(ip)?;
                ui::done(&format!("本机的 IP 已设为 {ip}"));
                return Ok(());
            };
            if !TrustList::update(|list| Ok(list.set_host(machine, &ip.to_string())))? {
                bail!("未配对：{machine}");
            }
            ui::done(&format!("{machine} 的 IP 已设为 {ip}"));
            return Ok(());
        }
        Command::Unpair { machine } => {
            if !TrustList::update(|list| Ok(list.remove(machine)))? {
                bail!("未配对：{machine}");
            }
            Folders::update(|folders| folders.forget(machine))?;
            ui::done(&format!("已取消与 {machine} 的配对"));
            return Ok(());
        }
        _ => {}
    }

    let git = Git::new(cli.dir);

    // 实际生效的设置：先读配置文件，再用命令行参数覆盖。
    // `info` 和 `pair` 也可以在仓库之外使用，此时取默认值。
    let in_repo = git.git_dir().is_ok();
    let mut config = if in_repo || !matches!(cli.command, Command::Info | Command::Pair { .. }) {
        Config::load(&git)?
    } else {
        Config::default()
    };
    if let Some(id) = cli.machine_id {
        config.machine_id = Some(id);
    }
    if let Command::Watch {
        poll_secs,
        debounce_ms,
        ..
    } = &cli.command
    {
        config.poll_interval_secs = poll_secs.unwrap_or(config.poll_interval_secs);
        config.debounce_ms = debounce_ms.unwrap_or(config.debounce_ms);
    }
    config.validate()?;
    let machine_id = config.machine_id_or_default()?;

    match cli.command {
        Command::Watch {
            until_stdin_closes, ..
        } => watch::watch(&git, &machine_id, &config, until_stdin_closes)?,
        Command::Fetch { peer } => fetch(&git, &machine_id, &config, peer.as_deref())?,
        Command::Service { action } => match action {
            ServiceAction::Run { log_file } => gitsync::service::supervise(&git, &log_file)?,
            ServiceAction::Install | ServiceAction::Uninstall => unreachable!("handled above"),
        },
        Command::Resolve { take, keep_mine } => {
            resolve(&git, &machine_id, &config, take, keep_mine)?
        }
        Command::Info => info(&machine_id)?,
        Command::Pair { code, host, port } => {
            let paired = match code {
                None => pair::wait(&machine_id, port, true)?,
                Some(code) => pair::join(&machine_id, &code, host.as_deref())?,
            };
            ui::done(&format!("已与 {} 配对", paired.machine));
            match &paired.host {
                Some(host) => println!("  {}{host}", label("IP", 4)),
                None => ui::note(&format!(
                    "未识别到对方的 IP，请运行 gitsync address {} <IP>",
                    paired.machine
                )),
            }
            for old in &paired.replaced {
                println!("  {}", dim(&format!("替换了 {old}")));
            }
            if config.transport == Transport::Ssh {
                ui::note("本仓库的配置仍为 transport = \"ssh\"，删除该行后配对才生效");
            }
        }
        Command::Connect { .. }
        | Command::Trust { .. }
        | Command::Address { .. }
        | Command::List { .. }
        | Command::Start(_)
        | Command::Stop(_)
        | Command::Remove(_)
        | Command::Repo { .. }
        | Command::Link { .. }
        | Command::Unlink { .. }
        | Command::Update { .. }
        | Command::Daemon { .. }
        | Command::Unpair { .. }
        | Command::Transfer { .. } => {
            unreachable!("handled above")
        }
        Command::Status => ui::print!("{}", Status::collect(&git, &machine_id, config)?),
    }
    Ok(())
}

/// `gitsync info`：本机的基本信息。
fn info(machine_id: &str) -> Result<()> {
    let allowed = Allowed::load()?;
    let folders = Folders::load()?.folders;
    let git = std::process::Command::new("git").arg("--version").output();
    let git = match &git {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(_) => "未安装".to_string(),
    };

    let line = |name: &str, value: &str| println!("{}{value}", label(name, 10));
    let system = format!(
        "（{} {}，git {}）",
        std::env::consts::OS,
        std::env::consts::ARCH,
        git.trim_start_matches("git version ")
    );
    line("版本", &format!("{}{}", bold(VERSION), dim(&system)));
    if let Some(latest) = update::available() {
        line(
            "新版本",
            &state(Tone::Warn, &format!("{latest}（gitsync update）")),
        );
    }
    line("本机", &bold(machine_id));
    line("密钥", &dim(&Identity::load_or_create()?.fingerprint));

    println!();
    // 查询服务可能失败（例如不支持的 init 系统），仍显示其余信息。
    match Service::machine().and_then(|service| Ok((service.state()?, service))) {
        Ok((state, service)) => {
            line("服务", &service_text(&state));
            line("日志", &dim(&service.log_hint()));
        }
        Err(err) => line("服务", &state(Tone::Bad, &error_text(&err))),
    }
    let ports = format!("{}（服务），{}（配对）", control::PORT, pair::DEFAULT_PORT);
    line("端口", &ports);
    let hosts: Vec<String> = allowed
        .allow_hosts
        .iter()
        .map(ToString::to_string)
        .collect();
    let hosts = if hosts.is_empty() {
        "不限".to_string()
    } else {
        hosts.join("、")
    };
    line("允许 IP", &hosts);
    let remote = if allowed.remote_control {
        "允许"
    } else {
        "禁止"
    };
    line("远程启停", remote);

    println!();
    let enabled = folders.iter().filter(|folder| folder.enabled).count();
    line("目录", &format!("{} 个，{enabled} 个已启用", folders.len()));
    line(
        "程序",
        &dim(&std::env::current_exe()?.display().to_string()),
    );
    line("数据", &dim(&config_dir()?.display().to_string()));
    Ok(())
}

fn service_text(service: &State) -> String {
    match (service.installed, service.running) {
        (false, _) => state(Tone::Off, "未安装（gitsync start）"),
        (true, true) => state(Tone::Good, "运行中"),
        (true, false) => state(Tone::Bad, "未运行（gitsync start）"),
    }
}

/// `gitsync list`：本机和已配对的机器，以及本机的同步目录。
fn list(machine_id: &str, json: bool) -> Result<()> {
    let found = Overview::load(machine_id)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(());
    }
    let own_ip = found.machine.ip.clone();
    let mut rows = vec![vec![
        ui::own_name(machine_id),
        own_ip.clone().unwrap_or_else(|| dim("未知")),
    ]];
    rows.extend(found.paired.iter().map(|machine| {
        let ip = machine.ip.clone().unwrap_or_else(|| dim("仅局域网"));
        vec![bold(&machine.name), ip]
    }));
    println!("{}", ui::table(&["机器", "IP"], rows));
    if found.paired.is_empty() {
        println!("{}", commands("还没有配对其他机器（gitsync pair）"));
    }
    if own_ip.is_none() && !found.paired.is_empty() {
        println!("{}", commands("设置本机的 IP：gitsync address <IP>"));
    }

    if found.folders.is_empty() {
        println!("{}  {}", title("目录"), commands("暂无（gitsync start .）"));
        return Ok(());
    }
    // 只写结论，完整的说明在 `gitsync status` 中。
    let short = |text: &StateText| state(text.tone, &text.state);
    let mut rows = Vec::new();
    for folder in &found.folders {
        rows.push(vec![
            bold(&folder.id.to_string()),
            "本机".to_string(),
            short(&folder.state),
            folder.branch.clone(),
            folder.path.clone(),
        ]);
        rows.extend(folder.machines.iter().map(|machine| {
            vec![
                String::new(),
                machine.name.clone(),
                short(&machine.state),
                String::new(),
                dim(&machine.path),
            ]
        }));
    }
    let headers = ["编号", "机器", "状态", "分支", "目录"];
    println!("{}", ui::table(&headers, rows));
    for folder in found.folders.iter().filter(|f| f.state.state == FAILED) {
        ui::failed(&format!("{}：{}", folder.id, folder.state.detail));
    }
    Ok(())
}

/// `gitsync fetch`：拉取所有已配置的对端（或其中一个），并打印变化。
/// 某个对端失败时继续处理其余的，但最后以错误退出。
fn fetch(git: &Git, machine_id: &str, config: &Config, only: Option<&str>) -> Result<()> {
    let mut peers = config.peers.clone();
    if config.discovery == Discovery::Mdns {
        for found in listen(git, machine_id, Duration::from_secs(2))? {
            // 已配置对端的地址优先于其公布的地址。
            if !peers.iter().any(|p| p.name == found.peer.name) {
                peers.push(found.peer);
            }
        }
    }
    for peer in remembered_peers(git, machine_id)? {
        if !peers.iter().any(|p| p.name == peer.name) {
            peers.push(peer);
        }
    }
    let peers = select(peers, only)?;
    let mut failed = 0;
    for peer in &peers {
        match fetch_peer(git, peer) {
            Ok(report) => {
                if report.changes.is_empty() {
                    ui::done(&format!("{}：已是最新", peer.name));
                }
                for change in &report.changes {
                    let what = match (&change.old, &change.new) {
                        (None, Some(new)) => format!("新增 {}", &new[..12]),
                        (Some(old), Some(new)) => format!("{}..{}", &old[..12], &new[..12]),
                        (_, None) => "已删除".to_string(),
                    };
                    ui::done(&format!("{}：{} {what}", peer.name, change.name));
                }
                if !report.has_snapshot {
                    ui::note(&format!(
                        "{}：没有找到快照；对方的 machine_id 是 {:?} 吗？",
                        peer.name, peer.name
                    ));
                }
            }
            Err(err) => {
                ui::failed(&format!("{}：{}", peer.name, error_text(&err)));
                failed += 1;
            }
        }
    }
    if failed > 0 {
        bail!("有 {failed} 台机器拉取失败");
    }
    Ok(())
}

/// 安装或更新本机的后台服务，并启动它。
fn install_service() -> Result<()> {
    // 旧版为每个仓库单独安装服务：移除它们，改由后台服务同步。
    for repo in gitsync::repos::list()?
        .iter()
        .filter(|repo| Path::new(repo).is_dir())
    {
        let git = Git::new(repo);
        let Ok(path) = folder_path(&git) else {
            continue;
        };
        if Service::remove_legacy(&git)? {
            Folders::update(|folders| folders.entry(&path).enabled = true)?;
            ui::done(&format!("已移除旧版服务：{path}"));
        }
    }

    let service = Service::machine()?;
    let word = if service.installed()? {
        "更新"
    } else {
        "安装"
    };
    service.install()?;
    ui::done(&format!(
        "后台服务已{word}，{}时自动启动",
        service.manager.starts_at()
    ));
    if let Some(note) = service.note() {
        ui::note(&note);
    }
    if Folders::load()?
        .folders
        .iter()
        .any(|f| f.enabled && gitsync::service::needs_folder_permission(&f.path))
    {
        ui::note("如果 macOS 弹窗询问文件夹权限，请点“允许”，否则无法同步");
    }
    if cfg!(windows) && word == "安装" {
        ui::note("请在管理员 PowerShell 中放行防火墙（只需一次）：");
        println!(
            "  {}",
            cyan(&format!(
                "netsh advfirewall firewall add rule name=\"gitsync\" dir=in action=allow program=\"{}\" protocol=TCP",
                service.exe.display()
            ))
        );
    }
    Ok(())
}

/// `gitsync update`
fn update_program(only_check: bool) -> Result<()> {
    let latest = update::check()?;
    if !latest.is_newer() {
        ui::done(&format!("已是最新版本 {VERSION}"));
        return Ok(());
    }
    println!("{} → {}", dim(VERSION), bold(&ui::green(&latest.version)));
    if only_check {
        ui::note("有新版本，运行 gitsync update 更新");
        return Ok(());
    }
    println!("{}", dim("正在下载……"));
    let exe = update::install(&latest)?;
    ui::done(&format!("已更新到 {}", latest.version));
    if Service::machine()?.installed()? {
        // 由新程序重新安装服务，这样服务的设置也是新版的。
        let status = std::process::Command::new(&exe)
            .args(["service", "install"])
            .status();
        if !status.is_ok_and(|status| status.success()) {
            bail!("程序已更新，但后台服务没有重新启动，请运行 gitsync service install");
        }
    }
    Ok(())
}

fn uninstall() -> Result<()> {
    let service = Service::machine()?;
    if !service.installed()? {
        bail!("后台服务未安装");
    }
    service.uninstall()?;
    ui::done("后台服务已移除，所有目录停止同步");
    Ok(())
}

/// 确保后台服务在运行，并且与本程序是同一个版本。
fn ensure_daemon() -> Result<()> {
    if daemon::is_running()? && daemon::running_version().as_deref() == Some(VERSION) {
        return Ok(());
    }
    install_service()?;
    // 等它真正运行：否则接着启动下一个目录时，会以为它没有运行而重新安装。
    let deadline = Instant::now() + Duration::from_secs(5);
    let ready = || -> Result<bool> {
        Ok(daemon::is_running()? && daemon::running_version().as_deref() == Some(VERSION))
    };
    while !ready()? && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// 编号为 `id` 的目录。
fn by_id<'a>(folders: &'a [Folder], id: &str) -> Result<&'a Folder> {
    let folder = folders.iter().find(|folder| folder.id.to_string() == id);
    folder.with_context(|| format!("没有编号 {id}（gitsync list）"))
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// 没有写编号时对哪些目录执行。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unnamed {
    Everything,
    /// 用于移除：漏写编号时不至于清空整个列表。
    CurrentFolder,
}

/// `targets` 所指的目录：编号、`all`，或目录（如 `.`，可以还不在列表中）。
fn target_paths(dir: &Path, targets: &Targets, unnamed: Unnamed) -> Result<Vec<String>> {
    if targets.ids.is_empty() && unnamed == Unnamed::CurrentFolder {
        return Ok(vec![folder_path(&Git::new(dir))?]);
    }
    // 先确认所有编号都存在，再开始执行。
    let folders = Folders::numbered()?;
    let everything = || folders.iter().map(|folder| folder.path.clone());
    let mut paths: Vec<String> = Vec::new();
    if targets.ids.is_empty() {
        paths.extend(everything());
    }
    for id in targets.ids.iter().flat_map(|ids| ids.split([',', '，'])) {
        let id = id.trim();
        match id {
            "" => {}
            "all" => paths.extend(everything()),
            id if !is_id(id) && dir.join(id).is_dir() => {
                paths.push(folder_path(&Git::new(dir.join(id)))?);
            }
            id => paths.push(by_id(&folders, id)?.path.clone()),
        }
    }
    if paths.is_empty() {
        bail!("还没有同步目录，请在仓库中运行 gitsync start . 加入");
    }
    let mut done = HashSet::new();
    paths.retain(|path| done.insert(path.clone()));
    Ok(paths)
}

/// 依次对 `paths` 执行 `act`。其中一个失败时继续处理其余的，但最后以错误退出。
fn each_path(paths: &[String], mut act: impl FnMut(&str) -> Result<()>) -> Result<()> {
    if let [path] = paths {
        return act(path);
    }
    let mut failed = 0;
    for path in paths {
        if let Err(err) = act(path) {
            ui::failed(&format!("{path}：{}", error_text(&err)));
            failed += 1;
        }
    }
    if failed > 0 {
        bail!("{failed} 个目录没有全部完成");
    }
    Ok(())
}

/// 当前目录是仓库但不在列表中：不带参数的 `gitsync start` 不会加入它，说明一下。
fn mention_unlisted(dir: &Path) -> Result<()> {
    if let Ok(path) = folder_path(&Git::new(dir)) {
        if Folders::load()?.get(&path).is_none() {
            ui::note("当前目录不在列表中，要同步它请运行 gitsync start .");
        }
    }
    Ok(())
}

/// `gitsync start` 和 `gitsync stop`。后台服务和其他机器同时处理所有目录，因此只需等最慢的
/// 一个，而不是逐个等。
fn switch(paths: &[String], action: Action, local: bool) -> Result<()> {
    let start = action == Action::Start;
    let prepare = |path: &str| {
        if Path::new(path).is_dir() {
            Service::remove_legacy(&Git::new(path))?;
        } else if start {
            bail!("目录不存在：{path}");
        }
        Ok(())
    };
    let mut ready: HashMap<&str, Result<()>> = HashMap::new();
    for some in paths.chunks(8) {
        std::thread::scope(|scope| {
            let checks: Vec<_> = some
                .iter()
                .map(|path| (path.as_str(), scope.spawn(move || prepare(path))))
                .collect();
            let checks = checks.into_iter();
            ready.extend(checks.map(|(path, check)| (path, check.join().expect("no panic"))));
        });
    }

    let mut folders: Vec<Folder> = Vec::new();
    if ready.values().any(|ready| ready.is_ok()) {
        folders = Folders::update(|all| {
            let ready = paths.iter().filter(|path| ready[path.as_str()].is_ok());
            let switched = ready.map(|path| {
                let folder = all.entry(path);
                folder.enabled = start;
                folder.clone()
            });
            switched.collect()
        })?;
        if start {
            ensure_daemon()?;
        }
    }
    let mut asked: HashMap<&str, Vec<Asked>> = HashMap::new();
    if !local {
        let folders: Vec<&Folder> = folders.iter().collect();
        let paths = folders.iter().map(|folder| folder.path.as_str());
        asked.extend(paths.zip(control::request_all(action, &folders)));
    }

    each_path(paths, |path| {
        if let Some(failed @ Err(_)) = ready.remove(path) {
            return failed;
        }
        let ours = wait_until_switched(path, start);
        // 本机失败时，对方也可能已经完成：同样等它结束并显示结果。
        let theirs = match asked.remove(path) {
            Some(asked) => others(asked, action),
            None => Ok(()),
        };
        ours.and(theirs)
    })
}

/// 等本机的同步启动或停止，并显示结果。
fn wait_until_switched(path: &str, start: bool) -> Result<()> {
    let git = Git::new(path);
    if !start {
        wait_until_stopped(&git)?;
        ui::done(&format!("已停止同步：{path}"));
    } else if wait_until_running(&git, path)? {
        ui::done(&format!("已开始同步：{path}"));
    } else {
        ui::note(&format!(
            "已启用，但同步还没有启动，请稍后查看（gitsync status）：{path}"
        ));
    }
    Ok(())
}

/// `gitsync remove`。目录可以已经不存在。
fn remove(path: &str, local: bool) -> Result<()> {
    let git = Git::new(path);
    // 旧版的服务不在同步列表中，但一样要能移除。
    let legacy = Path::new(path).is_dir() && Service::remove_legacy(&git)?;
    let folder = Folders::update(|folders| folders.remove(path))?;
    wait_until_stopped(&git)?;
    let recorded = gitsync::repos::forget(path)?;
    if folder.is_none() && !recorded && !legacy {
        bail!("不在同步列表中：{path}");
    }
    ui::done(&format!("已移除：{path}"));
    match folder {
        Some(folder) if !local => {
            let asked = control::request_all(Action::Unlink, &[&folder]);
            others(asked.into_iter().flatten().collect(), Action::Unlink)
        }
        _ => Ok(()),
    }
}

/// 等后台服务启动本目录的同步，否则紧接着的 `status` 或 `stop` 看到的是之前的状态。
/// 需要用户授权时给出提示，并多等一会儿。迟迟没有启动时返回 false。
fn wait_until_running(git: &Git, path: &str) -> Result<bool> {
    let mut deadline = Instant::now() + Duration::from_secs(8);
    let mut told = false;
    while !watch::is_running(git)? {
        if !told && daemon::needs_permission(path) {
            told = true;
            ui::note(&format!("等待授权：{}", gitsync::access::advice()));
            deadline = Instant::now() + Duration::from_secs(60);
        }
        if Instant::now() > deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(true)
}

/// 等后台服务结束本目录的同步，之后 `status` 才不会仍显示运行中。
fn wait_until_stopped(git: &Git) -> Result<()> {
    // 比后台服务等待它结束的时间（daemon::STOP_TIMEOUT）稍长。
    let deadline = Instant::now() + Duration::from_secs(18);
    // 目录已不存在时无法检查，也不会在运行。
    while watch::is_running(git).unwrap_or(false) {
        if Instant::now() > deadline {
            ui::note("本目录仍在同步，可能是在终端中运行了 gitsync watch，请按 Ctrl+C 停止它");
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

/// 已请一个目录对应的其他机器启动、停止或移除对应关系，等它们的结果并显示。
fn others(asked: Vec<Asked>, action: Action) -> Result<()> {
    let word = if action == Action::Start {
        "开始"
    } else {
        "停止"
    };
    if asked.is_empty() {
        if action == Action::Unlink {
            return Ok(());
        }
        ui::note(&format!(
            "未关联其他机器，仅本机{word}（gitsync link <对方目录>）"
        ));
        return Ok(());
    }
    let mut failed = 0;
    for (machine, result) in asked {
        let result = result.recv().unwrap_or_else(|_| bail!("请求意外中断"));
        match result {
            Ok(path) => ui::done(&format!("{machine}：已{word}（{path}）")),
            Err(err) => {
                ui::failed(&format!("{machine}：{word}失败：{}", error_text(&err)));
                failed += 1;
            }
        }
    }
    if failed > 0 && action == Action::Unlink {
        bail!("{failed} 台机器未通知到，请在对方目录中运行 gitsync remove");
    }
    if failed > 0 {
        bail!("{failed} 台机器未{word}，等对方在线后请重试");
    }
    Ok(())
}

/// `link` 和 `unlink` 中省略了机器时，使用 `names` 中唯一的一台。
fn only_machine<'a>(names: &[&'a str]) -> Result<&'a str> {
    match names {
        [] => bail!("还没有可用的机器"),
        [name] => Ok(name),
        names => bail!("有多台机器，请写明是哪一台：{}", names.join("、")),
    }
}

/// 把 `[编号] [机器]` 解析为目录和机器名。
fn folder_and_machine<'a>(dir: &Path, args: &'a [String]) -> Result<(String, Option<&'a str>)> {
    let (id, rest) = match args.split_first() {
        Some((id, rest)) if is_id(id) => (Some(id), rest),
        _ => (None, args),
    };
    let path = match id {
        Some(id) => by_id(&Folders::numbered()?, id)?.path.clone(),
        None => folder_path(&Git::new(dir))?,
    };
    match rest {
        [] => Ok((path, None)),
        [machine] => Ok((path, Some(machine))),
        [other, ..] => bail!("编号应为数字：{other}（gitsync list）"),
    }
}

/// 没有加引号的 `D:\code\proj` 在 zsh、bash 中会变成 `D:codeproj`。
fn lost_backslashes(path: &str) -> bool {
    let mut chars = path.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.next() == Some(':')
        && !path.contains(['\\', '/'])
}

/// `gitsync link [编号] [机器] <对方目录>`
fn link(dir: &Path, args: &[String]) -> Result<()> {
    let Some((theirs, args)) = args.split_last() else {
        unreachable!("clap requires at least one argument");
    };
    let paired = TrustList::load()?.peers;
    if is_id(theirs) || paired.iter().any(|peer| peer.machine == *theirs) {
        bail!("缺少对方目录（gitsync link [编号] [机器] <对方目录>）");
    }
    if lost_backslashes(theirs) {
        bail!("路径中的 \\ 被终端去掉了（{theirs}），请加上单引号，如 'D:\\code\\proj'");
    }
    let (ours, machine) = folder_and_machine(dir, args)?;
    let machine = match machine {
        Some(machine) => machine,
        None if paired.is_empty() => bail!("还没有配对的机器（gitsync pair）"),
        None => only_machine(
            &paired
                .iter()
                .map(|p| p.machine.as_str())
                .collect::<Vec<_>>(),
        )?,
    };
    let git = Git::new(&ours);
    let Some(repo) = repo_id(&git)? else {
        bail!("本仓库还没有提交，请先提交一次");
    };
    Service::remove_legacy(&git)?;
    // 先让对方确认：对方拒绝时两边都不会留下记录。
    let theirs = control::request(machine, Action::Link, &repo, theirs, &ours)?;
    Folders::update(|folders| {
        let folder = folders.entry(&ours);
        folder.set_link(machine, &theirs);
        folder.enabled = true;
    })?;
    ensure_daemon()?;
    let running = wait_until_running(&git, &ours)?;
    ui::done(match running {
        true => "已关联，开始同步",
        false => "已关联，但本机的同步还没有启动，请稍后查看（gitsync status）",
    });
    let columns = ui::width(machine).max(4) + 2;
    println!("  {}{ours}", label("本机", columns));
    println!("  {}{theirs}", label(machine, columns));
    Ok(())
}

/// `gitsync unlink [编号] [机器]`
fn unlink(dir: &Path, args: &[String]) -> Result<()> {
    let (ours, machine) = folder_and_machine(dir, args)?;
    let folders = Folders::load()?;
    let links = folders.get(&ours).map_or(&[][..], |folder| &folder.links);
    let machine = match machine {
        Some(machine) => machine,
        None if links.is_empty() => bail!("未关联其他机器：{ours}"),
        None => only_machine(&links.iter().map(|l| l.machine.as_str()).collect::<Vec<_>>())?,
    };
    let Some(theirs) = links.iter().find(|link| link.machine == machine) else {
        bail!("未关联 {machine}");
    };
    // 目录可能已经不存在。
    let repo = repo_id(&Git::new(&ours)).ok().flatten().unwrap_or_default();
    let told = control::request(machine, Action::Unlink, &repo, &theirs.path, &ours);
    Folders::update(|folders| {
        if let Some(folder) = folders.get_mut(&ours) {
            folder.unlink(machine);
        }
    })?;
    ui::done(&format!("已取消关联 {machine}：{ours}"));
    if let Err(err) = told {
        bail!(
            "{machine} 未通知到，请在对方目录中运行 gitsync unlink：{}",
            error_text(&err)
        );
    }
    Ok(())
}

/// 所有拉取过或在配置中的对端，不包括本机。
fn known_peers(git: &Git, machine_id: &str, config: &Config) -> Result<Vec<Peer>> {
    let mut peers = config.peers.clone();
    for peer in remembered_peers(git, machine_id)? {
        if !peers.iter().any(|p| p.name == peer.name) {
            peers.push(peer);
        }
    }
    for name in fetched_peer_names(git)? {
        if name != machine_id && !peers.iter().any(|p| p.name == name) {
            peers.push(Peer::new(name, ""));
        }
    }
    Ok(peers)
}

/// `gitsync resolve`：列出冲突，或处理冲突（`--take <peer>`、
/// `--keep-mine [peer]`）。
fn resolve(
    git: &Git,
    machine_id: &str,
    config: &Config,
    take: Option<String>,
    keep_mine: Option<String>,
) -> Result<()> {
    let (side, only) = match (take, keep_mine) {
        (Some(peer), _) => (Some(Side::Theirs), Some(peer)),
        (None, Some(peer)) => (Some(Side::Mine), Some(peer).filter(|p| !p.is_empty())),
        (None, None) => (None, None),
    };
    // 后台的 watch 也会修改工作区。
    let _lock = repo_lock(&git.git_dir()?)?;
    // 与磁盘上的当前内容比较（并让下面的 `git diff` 能显示出来）。
    snapshot::snapshot(git, machine_id)?;
    let mut conflicts = Vec::new();
    for peer in select(known_peers(git, machine_id, config)?, only.as_deref())? {
        if let Plan::Conflict { files } = sync::plan(git, machine_id, &peer.name)? {
            conflicts.push((peer.name, files));
        }
    }
    if conflicts.is_empty() {
        ui::done("没有冲突");
        return Ok(());
    }

    let Some(side) = side else {
        for (peer, files) in &conflicts {
            let theirs = snapshot::wip_ref(peer);
            let mine = snapshot::wip_ref(machine_id);
            println!("{}", ui::red(&format!("与 {peer} 冲突")));
            for file in files {
                println!("  {}", bold(file));
            }
            let show = |name, command: String| println!("  {}{command}", label(name, 6));
            show("比较", cyan(&format!("git diff {mine} {theirs} -- <文件>")));
            show("对方", cyan(&format!("git show {theirs}:<文件>")));
        }
        println!("\n{}", title("解决"));
        for (command, about) in [
            ("gitsync resolve --take <机器>", "采用对方的版本"),
            (
                "gitsync resolve --keep-mine",
                "采用本机的版本（可先手动编辑）",
            ),
        ] {
            println!("  {}  {about}", cyan(&ui::pad(command, 29)));
        }
        return Ok(());
    };

    for (peer, _) in &conflicts {
        let report = sync::resolve(git, machine_id, peer, side)?;
        let whose = if side == Side::Mine {
            "本机"
        } else {
            "对方"
        };
        ui::done(&format!("已解决与 {peer} 的冲突，采用{whose}的版本"));
        for file in &report.applied_files {
            println!("  {file}");
        }
    }
    Ok(())
}

/// `gitsync transfer ...`
fn run_transfer(action: &TransferAction, local_machine: Option<String>) -> Result<()> {
    match action {
        TransferAction::Send {
            machine,
            paths,
            resume,
            json,
            until_stdin_closes,
        } => {
            let record = transfer::send(SendOptions {
                machine: machine.clone(),
                paths: paths.clone(),
                resume_id: resume.clone(),
                json: *json,
                until_stdin_closes: *until_stdin_closes,
                local_machine,
            })?;
            if !*json {
                match record.status {
                    TransferStatus::Completed => ui::done(&format!(
                        "已发送到 {machine}：{}（{} 个文件，{}）",
                        record.title,
                        record.total_files,
                        format_bytes(record.total_bytes)
                    )),
                    TransferStatus::Paused => ui::note(&format!(
                        "已暂停发送到 {machine}：{}（已传 {} / {}），可稍后继续",
                        record.title,
                        format_bytes(record.transferred_bytes),
                        format_bytes(record.total_bytes)
                    )),
                    _ => {}
                }
            }
            Ok(())
        }
        TransferAction::List { json } => {
            let config = TransferConfig::load()?.effective()?;
            let transfers = TransferStore::load()?;
            if *json {
                println!(
                    "{}",
                    serde_json::to_string(&TransferList { config, transfers })?
                );
                return Ok(());
            }
            println!(
                "{}{}",
                label("保存目录", 10),
                if config.enabled {
                    config.receive_dir.clone()
                } else {
                    format!("{}（已关闭自动接收）", config.receive_dir)
                }
            );
            if transfers.is_empty() {
                println!("{}", dim("暂无传输记录"));
                return Ok(());
            }
            for item in transfers {
                let arrow = match item.direction {
                    Direction::Send => "↑ 发给",
                    Direction::Receive => "↓ 来自",
                };
                let (tone, text) = match item.status {
                    TransferStatus::Running => (Tone::Busy, "传输中"),
                    TransferStatus::Paused => (Tone::Warn, "已暂停"),
                    TransferStatus::Completed => (Tone::Good, "已完成"),
                    TransferStatus::Failed => (Tone::Bad, "失败"),
                };
                println!(
                    "  {} {} {} · {} · {} / {} · {}",
                    dim(&item.id[..item.id.len().min(8)]),
                    arrow,
                    bold(&item.peer),
                    item.title,
                    format_bytes(item.transferred_bytes),
                    format_bytes(item.total_bytes),
                    state(tone, text)
                );
                if let Some(err) = item.error {
                    println!("    {}", dim(&err));
                }
            }
            Ok(())
        }
        TransferAction::Config {
            receive_dir,
            enabled,
            json,
        } => {
            let effective = if receive_dir.is_some() || enabled.is_some() {
                transfer::set_config(receive_dir.clone(), *enabled)?
            } else {
                TransferConfig::load()?.effective()?
            };
            if *json {
                println!("{}", serde_json::to_string(&effective)?);
                return Ok(());
            }
            println!("{}{}", label("保存目录", 10), effective.receive_dir);
            println!(
                "{}{}",
                label("自动接收", 10),
                if effective.enabled { "开启" } else { "关闭" }
            );
            Ok(())
        }
        TransferAction::Remove { id } => {
            if !TransferStore::remove(id)? {
                bail!("找不到传输记录：{id}");
            }
            ui::done("已移除传输记录");
            Ok(())
        }
        TransferAction::Clear => {
            let count = TransferStore::clear_completed()?;
            ui::done(&format!("已清除 {count} 条已完成记录"));
            Ok(())
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// `gitsync trust <machine> <fingerprint>`
fn trust(machine: &str, fingerprint: &str) -> Result<()> {
    gitsync::snapshot::validate_machine_id(machine)?;
    let (replaced, key) = TrustList::update(|list| {
        let replaced = list.add(machine, fingerprint)?;
        Ok((
            replaced,
            list.key_for(machine).unwrap_or_default().to_string(),
        ))
    })?;
    ui::done(&format!("已信任 {machine}（{key}）"));
    for old in replaced {
        println!("  {}", dim(&format!("替换了 {} {}", old.machine, old.key)));
    }
    Ok(())
}

/// 所有 `peers`，或只有名为 `only` 的那个。
fn select(peers: Vec<Peer>, only: Option<&str>) -> Result<Vec<Peer>> {
    let peers: Vec<_> = peers
        .into_iter()
        .filter(|peer| only.is_none_or(|name| peer.name == name))
        .collect();
    if peers.is_empty() {
        match only {
            Some(name) => bail!("找不到机器 {name:?}"),
            None => bail!("还没有其他机器，请先配对（gitsync pair）"),
        }
    }
    Ok(peers)
}

/// 在 `wait` 时间内收到的、局域网中正在公布本仓库的对端。
fn listen(git: &Git, machine_id: &str, wait: Duration) -> Result<Vec<Found>> {
    let Some(repo) = repo_id(git)? else {
        bail!("本仓库还没有提交，请先提交一次");
    };
    let mdns = Mdns::start()?;
    let events = mdns.browse(&repo, machine_id)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<Found> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(PeerEvent::Found(peer)) => {
                found.retain(|f| f.peer.name != peer.peer.name);
                found.push(peer);
            }
            Ok(PeerEvent::Lost(name)) => found.retain(|f| f.peer.name != name),
            Err(_) => break,
        }
    }
    found.sort_by(|a, b| a.peer.name.cmp(&b.peer.name));
    Ok(found)
}
