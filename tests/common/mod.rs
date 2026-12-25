//! 集成测试共用的辅助函数：一次性 git 仓库。
// 每个测试文件只用到其中一部分辅助函数。
#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::sync::Once;

use gitsync::config::Config;
use gitsync::git::Git;
use tempfile::TempDir;

/// 让本进程使用临时的数据目录，测试绝不读写用户真实的 `~/.gitsync`。
fn isolate_config() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("gitsync-tests-{}", std::process::id()));
        std::env::set_var("GITSYNC_CONFIG_DIR", dir);
    });
}

/// 写入 `git` 所指仓库的配置文件（本进程的数据目录）。
pub fn write_config(git: &Git, text: &str) {
    write_config_file(&Config::path(git).unwrap(), text);
}

/// 写入 `git` 所指仓库的配置文件，数据目录为 `home`。
pub fn write_config_in(home: &Path, git: &Git, text: &str) {
    write_config_file(&Config::path_in(home, git).unwrap(), text);
}

fn write_config_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// 一个带有本地身份的空仓库（使测试不依赖全局 git 配置）。
pub fn empty_repo() -> (TempDir, Git) {
    isolate_config();
    let dir = TempDir::new().unwrap();
    let git = Git::new(dir.path());
    git.run(&["init", "-q", "-b", "main"]).unwrap();
    git.run(&["config", "user.name", "Test"]).unwrap();
    git.run(&["config", "user.email", "test@example.com"])
        .unwrap();
    (dir, git)
}

/// 一个仅有一个提交的仓库，包含 `a.txt` 和 `b.txt`。
pub fn repo() -> (TempDir, Git) {
    let (dir, git) = empty_repo();
    write(dir.path(), "a.txt", "a\n");
    write(dir.path(), "b.txt", "b\n");
    git.run(&["add", "."]).unwrap();
    // 用路径使第一个提交（对端据此匹配的仓库 id）保持唯一，
    // 即使并行运行的测试在同一秒内创建仓库也是如此。
    let message = format!("initial {}", dir.path().display());
    git.run(&["commit", "-q", "-m", &message]).unwrap();
    (dir, git)
}

pub fn write(dir: &Path, name: &str, contents: &str) {
    fs::write(dir.join(name), contents).unwrap();
}

/// `source` 的克隆，用来代表第二台机器。
pub fn clone_of(source: &Path) -> (TempDir, Git) {
    let dir = TempDir::new().unwrap();
    let git = Git::new(dir.path());
    Git::new(".")
        .run(&[
            "clone",
            "-q",
            source.to_str().unwrap(),
            dir.path().to_str().unwrap(),
        ])
        .unwrap();
    git.run(&["config", "user.name", "Test"]).unwrap();
    git.run(&["config", "user.email", "test@example.com"])
        .unwrap();
    (dir, git)
}

/// 创建一个修改 `file` 的提交。
pub fn commit(dir: &Path, git: &Git, file: &str, contents: &str) -> String {
    write(dir, file, contents);
    git.run(&["add", file]).unwrap();
    git.run(&["commit", "-q", "-m", &format!("edit {file}")])
        .unwrap();
    git.run(&["rev-parse", "HEAD"]).unwrap()
}
