//! 对系统 `git` 程序的简单封装（DESIGN.md §5：使用用户自己的 git 和 ssh，
//! 而不是 git 库）。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{bail, Context, Result};

use crate::text::exit_text;

/// 让一个文件被忽略的规则在哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoredBy {
    /// 仓库的 `.gitignore`：会同步，两边相同。
    Repository,
    /// 全局忽略文件或 `.git/info/exclude`：对方没有这条规则。
    ThisMachine,
}

/// 一个 git 仓库，以其工作目录定位。
#[derive(Debug, Clone)]
pub struct Git {
    workdir: PathBuf,
    places: Arc<Places>,
    /// 已经查到的结果，见 [`Git::remembering`]。
    known: Option<Arc<Mutex<Known>>>,
}

/// 仓库的位置：运行期间不会变，每个只查询一次。
#[derive(Debug, Default)]
struct Places {
    top: OnceLock<String>,
    git_dir: OnceLock<PathBuf>,
    common_dir: OnceLock<PathBuf>,
}

#[derive(Debug, Default)]
struct Known {
    outputs: HashMap<(PathBuf, Vec<String>), Output>,
    values: HashMap<String, String>,
    /// 读取失败时为 `Some(None)`，改为逐个查询。
    refs: Option<Option<Arc<Refs>>>,
    /// 由对象 id 决定、永远不变的结果。
    facts: HashMap<String, String>,
}

/// 某一时刻的 HEAD、全部分支和 gitsync 的 ref，由一条 git 命令读出。
#[derive(Debug)]
pub struct Refs {
    /// 当前检出的分支；HEAD 游离时为 `None`。
    branch: Option<String>,
    head: Option<String>,
    /// ref 和它指向的对象，按名字排序。
    list: Vec<(String, String)>,
}

/// [`Refs`] 包含的范围。
const REFS: [&str; 4] = [
    "refs/heads/",
    "refs/gitsync/",
    "refs/gitsync-peers/",
    "refs/gitsync-state/",
];

impl Refs {
    /// 名字以 `prefixes` 之一开头的 ref：名字和对象。
    pub fn under<'a>(&'a self, prefixes: &'a [&str]) -> impl Iterator<Item = (&'a str, &'a str)> {
        let list = self.list.iter();
        list.filter(|(name, _)| prefixes.iter().any(|prefix| name.starts_with(prefix)))
            .map(|(name, oid)| (name.as_str(), oid.as_str()))
    }

    fn get(&self, name: &str) -> Option<String> {
        let at = self.list.iter().find(|(known, _)| known == name)?;
        Some(at.1.clone())
    }
}

/// 会改变 ref 或工作区的子命令：运行之后，之前的查询结果不再有效。
const CHANGES: &[&str] = &["fetch", "reset", "symbolic-ref", "update-ref"];

/// 快照提交中的记录。
#[derive(Debug, Clone)]
pub struct Recorded {
    pub tree: String,
    pub head: String,
    pub branch: String,
}

impl Recorded {
    /// 从以 NUL 分隔的三项读取。
    fn parse(text: &str) -> Self {
        let mut fields = text.split('\0');
        let mut next = || fields.next().unwrap_or("").trim().to_string();
        Self {
            tree: next(),
            head: next(),
            branch: next(),
        }
    }
}

/// 只读的子命令：仓库没有变化时，结果总是相同。
const QUERIES: &[&str] = &[
    "config",
    "for-each-ref",
    "log",
    "rev-list",
    "rev-parse",
    "symbolic-ref",
];

impl Git {
    pub fn new(workdir: impl Into<PathBuf>) -> Self {
        Self {
            workdir: workdir.into(),
            places: Arc::default(),
            known: None,
        }
    }

    /// 同一个仓库，但相同的查询只运行一次 git：启动 git 需要几毫秒，在 Windows 上更久。
    /// 用于一次操作，用完即弃：通过它修改仓库后会重新查询，但看不到别的程序同时做的修改，
    /// 需要最新状态的地方先调用 [`Git::forget`]。
    /// 对已经如此得到的仓库再次调用，共用同一份结果。
    pub fn remembering(&self) -> Self {
        Self {
            workdir: self.workdir.clone(),
            places: self.places.clone(),
            known: Some(self.known.clone().unwrap_or_default()),
        }
    }

    fn known(&self) -> Option<MutexGuard<'_, Known>> {
        let known = self.known.as_ref()?;
        Some(known.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// 忘记可能已经变化的查询结果。
    pub fn forget(&self) {
        if let Some(mut known) = self.known() {
            let facts = std::mem::take(&mut known.facts);
            *known = Known {
                facts,
                ..Known::default()
            };
        }
    }

    /// HEAD、分支和 gitsync 的 ref。用 [`Git::remembering`] 得到的仓库只读取一次。
    pub fn refs(&self) -> Result<Arc<Refs>> {
        if let Some(refs) = self.known().and_then(|known| known.refs.clone().flatten()) {
            return Ok(refs);
        }
        // `%01` 结束一条记录：trailer 的值带有换行。
        let format = "--format=%(HEAD)%00%(refname)%00%(objectname)%00%(tree)\
             %00%(trailers:key=gitsync-head,valueonly)\
             %00%(trailers:key=gitsync-branch,valueonly)%01";
        let args = [&["for-each-ref", format], &REFS[..]].concat();
        let out = self.run(&args)?;
        let (mut head, mut branch) = (None, None);
        let (mut list, mut facts) = (Vec::new(), Vec::new());
        for record in out.split('\u{1}') {
            let fields: Vec<&str> = record.trim_start_matches('\n').splitn(4, '\0').collect();
            let [current, name, oid, recorded] = fields[..] else {
                continue;
            };
            if current == "*" {
                branch = name.strip_prefix("refs/heads/").map(str::to_string);
                head = Some(oid.to_string());
            }
            if name.starts_with("refs/gitsync") {
                facts.push((format!("recorded {oid}"), recorded.to_string()));
            }
            list.push((name.to_string(), oid.to_string()));
        }
        if branch.is_none() {
            // HEAD 游离，或还没有提交。
            head = self.try_run(&["rev-parse", "--verify", "-q", "HEAD"])?;
            branch = self.try_run(&["symbolic-ref", "--short", "-q", "HEAD"])?;
        }
        let refs = Arc::new(Refs { branch, head, list });
        if let Some(mut known) = self.known() {
            known.refs = Some(Some(refs.clone()));
            known.facts.extend(facts);
        }
        Ok(refs)
    }

    /// 只在记住结果时使用 [`Git::refs`]：否则只查一项更快。
    fn known_refs(&self) -> Option<Arc<Refs>> {
        if let Some(refs) = self.known()?.refs.clone() {
            return refs;
        }
        // 例如某个 ref 指向的对象已损坏。
        let refs = self.refs().ok();
        if refs.is_none() {
            self.known()?.refs = Some(None);
        }
        refs
    }

    /// `name` 指向的对象；不存在时为 `None`。
    pub fn rev(&self, name: &str) -> Result<Option<String>> {
        if name == "HEAD" || REFS.iter().any(|prefix| name.starts_with(prefix)) {
            if let Some(refs) = self.known_refs() {
                return Ok(match name {
                    "HEAD" => refs.head.clone(),
                    _ => refs.get(name),
                });
            }
        }
        self.try_run(&["rev-parse", "--verify", "-q", name])
    }

    /// 当前检出的分支；HEAD 游离时为 `None`。
    pub fn branch(&self) -> Result<Option<String>> {
        match self.known_refs() {
            Some(refs) => Ok(refs.branch.clone()),
            None => self.try_run(&["symbolic-ref", "--short", "-q", "HEAD"]),
        }
    }

    /// 把 gitsync 自己的 ref `name` 从 `old` 改为 `new`。`old` 为空表示必须尚不存在，
    /// 为 `None` 时不检查。记住的结果随之更新，不必重新读取。
    pub fn set_own_ref(&self, name: &str, new: &str, old: Option<&str>) -> Result<()> {
        debug_assert!(name.starts_with("refs/gitsync"));
        let known = self.known().and_then(|known| known.refs.clone().flatten());
        let args = ["update-ref", "-m", "gitsync", name, new];
        self.run(&[&args[..], old.as_slice()].concat())?;
        if let (Some(refs), Some(mut known)) = (known, self.known()) {
            let mut list = refs.list.clone();
            match list.binary_search_by(|(known, _)| known.as_str().cmp(name)) {
                Ok(at) => list[at].1 = new.to_string(),
                Err(at) => list.insert(at, (name.to_string(), new.to_string())),
            }
            let (branch, head) = (refs.branch.clone(), refs.head.clone());
            known.refs = Some(Some(Arc::new(Refs { branch, head, list })));
        }
        Ok(())
    }

    /// 快照提交 `snapshot`（对象 id）中的记录。
    pub fn recorded(&self, snapshot: &str) -> Result<Recorded> {
        let text = self.fact(&format!("recorded {snapshot}"), || {
            self.run(&[
                "log",
                "-1",
                "--format=%T%x00%(trailers:key=gitsync-head,valueonly)\
                 %x00%(trailers:key=gitsync-branch,valueonly)",
                snapshot,
            ])
        })?;
        Ok(Recorded::parse(&text))
    }

    /// `ancestor` 是否是 `descendant` 的祖先或就是它；两者都是对象 id。
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        if ancestor == descendant {
            return Ok(true);
        }
        // 共同祖先就是其中一个时，一次查询可以回答两个方向。
        let pair = [ancestor.min(descendant), ancestor.max(descendant)];
        let base = self.fact(&format!("base {} {}", pair[0], pair[1]), || {
            let base = self.try_run(&["merge-base", pair[0], pair[1]])?;
            Ok(base.unwrap_or_default())
        })?;
        Ok(base == ancestor)
    }

    /// 与 [`Git::once`] 相同，但用于由对象 id 决定、永远不变的结果。
    pub fn fact(&self, key: &str, compute: impl FnOnce() -> Result<String>) -> Result<String> {
        if let Some(value) = self.known().and_then(|known| known.facts.get(key).cloned()) {
            return Ok(value);
        }
        let value = compute()?;
        if let Some(mut known) = self.known() {
            known.facts.insert(key.to_string(), value.clone());
        }
        Ok(value)
    }

    /// 计算 `key` 对应的值；用 [`Git::remembering`] 得到的仓库只计算一次。
    pub fn once(&self, key: &str, compute: impl FnOnce() -> Result<String>) -> Result<String> {
        if let Some(value) = self
            .known()
            .and_then(|known| known.values.get(key).cloned())
        {
            return Ok(value);
        }
        let value = compute()?;
        if let Some(mut known) = self.known() {
            known.values.insert(key.to_string(), value.clone());
        }
        Ok(value)
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// 仓库的顶层目录。git 输出的路径都相对于它，而以路径为参数的命令相对于当前目录。
    pub fn top(&self) -> Result<Git> {
        Ok(Git {
            workdir: self.top_path()?.into(),
            places: self.places.clone(),
            known: self.known.clone(),
        })
    }

    /// 顶层目录，按 git 的写法。
    pub fn top_path(&self) -> Result<String> {
        if let Some(top) = self.places.top.get() {
            return Ok(top.clone());
        }
        let top = self.run(&["rev-parse", "--show-toplevel"])?;
        Ok(self.places.top.get_or_init(|| top).clone())
    }

    /// 运行 `git <args>` 并返回标准输出：去除首尾空白，`-z` 的输出则保持原样，
    /// 因为文件名可以以空格开头。git 失败则返回错误。
    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_env(args, &[])
    }

    /// 与 [`Git::run`] 相同，但可附加环境变量。
    pub fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<String> {
        let output = self.output(args, envs)?;
        if !output.status.success() {
            bail!(failure(args, &output));
        }
        Ok(stdout(args, &output))
    }

    /// 用于可能确实查不到结果的查询，例如 `rev-parse --verify -q` 或
    /// `symbolic-ref -q`：退出码 1 表示 `None`。
    pub fn try_run(&self, args: &[&str]) -> Result<Option<String>> {
        self.try_run_env(args, &[])
    }

    /// 与 [`Git::try_run`] 相同，但可附加环境变量。
    pub fn try_run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<Option<String>> {
        let output = self.output(args, envs)?;
        match output.status.code() {
            Some(0) => Ok(Some(stdout(args, &output))),
            Some(1) => Ok(None),
            _ => bail!(failure(args, &output)),
        }
    }

    /// 用于退出码 1 是一种结果而非错误的命令（例如 `merge-tree` 在有冲突时返回 1）：
    /// 返回退出码是否为 0，以及未经修剪的原始标准输出。
    pub fn run_ok_or_1(&self, args: &[&str]) -> Result<(bool, String)> {
        let output = self.output(args, &[])?;
        match output.status.code() {
            Some(code @ (0 | 1)) => Ok((
                code == 0,
                String::from_utf8_lossy(&output.stdout).into_owned(),
            )),
            _ => bail!(failure(args, &output)),
        }
    }

    /// `paths`（相对于仓库顶层目录）中按现有规则会被忽略的，不管是否已提交，
    /// 以及规则在哪里。本仓库必须是顶层目录。
    pub fn ignored(&self, paths: &[&str]) -> Result<Vec<(String, IgnoredBy)>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let args = ["check-ignore", "-v", "-z", "--stdin", "--no-index"];
        let text = self.check_ignore(&args, paths)?;
        // 每个文件四项：规则所在的文件、行号、规则、路径。
        let mut fields = text.split('\0');
        let mut found = Vec::new();
        while let (Some(source), Some(_), Some(rule), Some(path)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        {
            // `!` 开头的规则表示不忽略。
            if !rule.starts_with('!') {
                // 仓库中 `.gitignore` 的位置以相对路径给出，全局忽略文件则是绝对路径。
                let source = Path::new(source);
                let by = match source.is_relative() && source.ends_with(".gitignore") {
                    true => IgnoredBy::Repository,
                    false => IgnoredBy::ThisMachine,
                };
                found.push((path.to_string(), by));
            }
        }
        Ok(found)
    }

    /// `paths`（相对于工作目录，互不相同）是否全部被忽略。已提交或已暂存的文件不算，
    /// 因为它们的改动仍然会同步。
    pub fn all_ignored(&self, paths: &[&str]) -> Result<bool> {
        let text = self.check_ignore(&["check-ignore", "-z", "--stdin"], paths)?;
        Ok(text.matches('\0').count() == paths.len())
    }

    fn check_ignore(&self, args: &[&str], paths: &[&str]) -> Result<String> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&self.workdir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("无法运行 git")?;
        let mut stdin = child.stdin.take().expect("piped");
        let input = paths.join("\0");
        // git 边读边输出，因此不能写完再读。
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let output = child.wait_with_output().context("无法运行 git")?;
        let _ = writer.join();
        if !matches!(output.status.code(), Some(0 | 1)) {
            bail!(failure(args, &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// `.git` 目录的绝对路径。
    pub fn git_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = self.places.git_dir.get() {
            return Ok(dir.clone());
        }
        let dir = self.run(&["rev-parse", "--absolute-git-dir"])?;
        Ok(self.places.git_dir.get_or_init(|| dir.into()).clone())
    }

    /// 共享的 `.git` 目录（普通仓库与 [`Git::git_dir`] 相同；git worktree 返回主仓库的 `.git`）。
    pub fn git_common_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = self.places.common_dir.get() {
            return Ok(dir.clone());
        }
        let raw = self.run(&["rev-parse", "--git-common-dir"])?;
        let path = PathBuf::from(&raw);
        let path = if path.is_absolute() {
            path
        } else {
            self.workdir.join(path)
        };
        Ok(self.places.common_dir.get_or_init(|| path).clone())
    }

    fn output(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<Output> {
        // `symbolic-ref -m` 是写入，其他用法只读。
        let query = envs.is_empty()
            && args.first().is_some_and(|cmd| QUERIES.contains(cmd))
            && !args.starts_with(&["symbolic-ref", "-m"]);
        if !query || self.known.is_none() {
            let output = self.start(args, envs);
            let writes_files = args.starts_with(&["read-tree", "-m", "-u"]);
            if writes_files || CHANGES.contains(&subcommand(args)) {
                self.forget();
            }
            return output;
        }
        let args_key = args.iter().map(ToString::to_string).collect();
        let key = (self.workdir.clone(), args_key);
        if let Some(output) = self
            .known()
            .and_then(|known| known.outputs.get(&key).cloned())
        {
            return Ok(output);
        }
        let output = self.start(args, envs)?;
        if let Some(mut known) = self.known() {
            known.outputs.insert(key, output.clone());
        }
        Ok(output)
    }

    fn start(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<Output> {
        Command::new("git")
            .arg("-C")
            .arg(&self.workdir)
            .args(args)
            .envs(envs.iter().copied())
            .output()
            .context("无法运行 `git`；是否已安装并加入 PATH？")
    }
}

fn stdout(args: &[&str], output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stdout);
    match args.contains(&"-z") {
        true => text.into_owned(),
        false => text.trim().to_string(),
    }
}

/// 跳过 `-c name=value` 选项，找出子命令名。
fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let mut rest = args;
    while let ["-c", _, tail @ ..] = rest {
        rest = tail;
    }
    rest.first().copied().unwrap_or("")
}

/// 拉取失败时 git 总会附加的几行，不说明原因（git 会按系统语言显示）。
const NOISE: &[&str] = &[
    "Could not read from remote repository",
    "Please make sure you have the correct access rights",
    "and the repository exists.",
    "无法读取远程仓库",
    "请确认您有正确的访问权限并且仓库存在",
];

/// 对失败的 git 命令的简短单行描述：子命令加上 git 的输出，
/// 去掉其中的通用建议段落。
fn failure(args: &[&str], output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !NOISE.iter().any(|noise| line.contains(noise)))
        .collect();
    if message
        .iter()
        .any(|line| line.contains("not a git repository"))
    {
        return "这里不是 git 仓库；请进入仓库目录，或用 -C 指定".to_string();
    }
    let subcommand = subcommand(args);
    if message.is_empty() {
        format!("`git {subcommand}` 失败（{}）", exit_text(output.status))
    } else {
        format!("`git {subcommand}` 失败：{}", message.join(" / "))
    }
}
