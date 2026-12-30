//! `gitsync list` 的内容：本机、已配对的机器，以及同步目录的状态。
//!
//! 桌面应用（`app/`）读取它的 JSON（`gitsync list --json`），因此字段只增加，不改名也不删除。

use std::net::IpAddr;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::config::Config;
use crate::daemon;
use crate::folders::{Folder, Folders};
use crate::git::Git;
use crate::status::{stopped_watcher, Status};
use crate::text::error_text;
use crate::trust::TrustList;
use crate::ui::{self, Tone};
use crate::update::VERSION;
use crate::watch;

/// 读取目录的状态失败；原因在 `detail` 中。
pub const FAILED: &str = "出错";

#[derive(Debug, Serialize)]
pub struct Overview {
    pub version: &'static str,
    /// 本机。
    pub machine: MachineRow,
    /// 已配对的机器。
    pub paired: Vec<MachineRow>,
    pub folders: Vec<FolderRow>,
}

#[derive(Debug, Serialize)]
pub struct MachineRow {
    pub name: String,
    pub ip: Option<String>,
}

/// 本机的一个同步目录。
#[derive(Debug, Serialize)]
pub struct FolderRow {
    pub id: u32,
    pub path: String,
    pub enabled: bool,
    /// 当前分支；目录不存在或出错时为空。
    pub branch: String,
    #[serde(flatten)]
    pub state: StateText,
    /// 其他机器上对应的目录。
    pub machines: Vec<LinkRow>,
}

#[derive(Debug, Serialize)]
pub struct LinkRow {
    pub name: String,
    /// 没有关联目录时为空。
    pub path: String,
    #[serde(flatten)]
    pub state: StateText,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateText {
    pub tone: Tone,
    /// 结论，如“运行中”。
    pub state: String,
    /// 完整的说明；没有更多内容时与 `state` 相同。
    pub detail: String,
}

impl StateText {
    fn new(tone: Tone, detail: &str) -> Self {
        Self {
            tone,
            state: ui::brief(detail).to_string(),
            detail: detail.to_string(),
        }
    }
}

impl Overview {
    pub fn load(machine_id: &str) -> Result<Self> {
        let paired = TrustList::load()?.peers;
        let folders = Folders::numbered()?;
        Ok(Self {
            version: VERSION,
            machine: MachineRow {
                name: machine_id.to_string(),
                ip: crate::address::own().map(|ip: IpAddr| ip.to_string()),
            },
            paired: paired
                .into_iter()
                .map(|peer| MachineRow {
                    name: peer.machine,
                    ip: peer.host,
                })
                .collect(),
            // 每个目录要运行许多次 git，因此同时检查。
            folders: folders
                .chunks(8)
                .flat_map(|some| {
                    std::thread::scope(|scope| {
                        let checks: Vec<_> = some
                            .iter()
                            .map(|folder| scope.spawn(|| FolderRow::load(folder)))
                            .collect();
                        let checks = checks.into_iter().map(|check| check.join());
                        checks.map(|row| row.expect("no panic")).collect::<Vec<_>>()
                    })
                })
                .collect(),
        })
    }
}

impl FolderRow {
    /// 一个仓库有问题时，状态写“出错”，其余的照常列出。
    fn load(folder: &Folder) -> Self {
        Self::read(folder).unwrap_or_else(|err| {
            let state = StateText {
                tone: Tone::Bad,
                state: FAILED.to_string(),
                detail: error_text(&err),
            };
            Self::new(folder, state)
        })
    }

    fn new(folder: &Folder, state: StateText) -> Self {
        Self {
            id: folder.id,
            path: folder.path.clone(),
            enabled: folder.enabled,
            branch: String::new(),
            state,
            // 读不到状态时也列出关联的机器，否则界面不知道它属于哪一台。
            machines: folder
                .links
                .iter()
                .map(|link| LinkRow {
                    name: link.machine.clone(),
                    path: link.path.clone(),
                    state: StateText::new(Tone::Off, "未知"),
                })
                .collect(),
        }
    }

    fn read(folder: &Folder) -> Result<Self> {
        if !Path::new(&folder.path).exists() {
            let state = StateText::new(Tone::Bad, "目录不存在");
            return Ok(Self::new(folder, state));
        }
        if folder.enabled
            && daemon::is_running().unwrap_or(false)
            && daemon::needs_permission(&folder.path)
        {
            let (tone, text) = stopped_watcher(&folder.path, true);
            return Ok(Self::stopped(
                folder,
                StateText::new(tone, text),
                String::new(),
            ));
        }
        let git = Git::new(&folder.path);
        // 同步未运行时不再扫描工作区和计算同步计划，避免已停止目录的状态随本地改动变化，
        // 也不必在定时刷新时反复写入临时 git 对象。
        if !watch::is_running(&git)? {
            let (tone, text) = stopped_watcher(&folder.path, folder.enabled);
            let branch = git.branch()?.unwrap_or_else(|| "游离".to_string());
            return Ok(Self::stopped(folder, StateText::new(tone, text), branch));
        }
        let git = git.remembering();
        let config = Config::load(&git)?;
        let machine_id = config.machine_id_or_default()?;
        let status = Status::brief(&git, &machine_id, config)?;
        let (tone, text) = status.watcher;
        let machines = status.machines().into_iter().map(|machine| LinkRow {
            name: machine.name.to_string(),
            path: machine.path.unwrap_or("").to_string(),
            state: StateText::new(machine.tone, machine.text()),
        });
        Ok(Self {
            branch: status.branch.as_deref().unwrap_or("游离").to_string(),
            machines: machines.collect(),
            ..Self::new(folder, StateText::new(tone, text))
        })
    }

    fn stopped(folder: &Folder, state: StateText, branch: String) -> Self {
        let peer_state = if folder.enabled {
            StateText::new(Tone::Off, "未运行（本机同步未运行）")
        } else {
            StateText::new(Tone::Off, "已停止（本机同步已停止）")
        };
        let machines = folder
            .links
            .iter()
            .map(|link| LinkRow {
                name: link.machine.clone(),
                path: link.path.clone(),
                state: peer_state.clone(),
            })
            .collect();
        Self {
            branch,
            machines,
            ..Self::new(folder, state)
        }
    }
}
