//! 把标准库、git 和 clap 给出的英文文字转换成中文界面使用的文字。

use std::io::{self, ErrorKind};
use std::process::ExitStatus;

/// 常见输入输出错误的中文说明；其他错误保留系统给出的原文。
pub fn io_text(err: &io::Error) -> String {
    match err.kind() {
        ErrorKind::ConnectionRefused => "连接被拒绝",
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
            "连接被关闭"
        }
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "连接超时",
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => "网络不可达",
        ErrorKind::AddrInUse => "端口已被占用",
        ErrorKind::PermissionDenied => "没有权限",
        ErrorKind::NotFound => "文件或目录不存在",
        _ => return err.to_string(),
    }
    .to_string()
}

/// 错误及其全部原因，写成一行。
pub fn error_text(err: &anyhow::Error) -> String {
    let causes: Vec<String> = err
        .chain()
        .map(|cause| match cause.downcast_ref::<io::Error>() {
            Some(err) => io_text(err),
            None => cause.to_string(),
        })
        .collect();
    causes.join("：")
}

pub fn exit_text(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("退出码 {code}"),
        None => status.to_string(),
    }
}

/// `seconds` 秒之前。
pub fn age_text(seconds: u64) -> String {
    match seconds {
        0 => "刚刚".to_string(),
        1..=59 => format!("{seconds} 秒前"),
        60..=3599 => format!("{} 分钟前", seconds / 60),
        3600..=86_399 => format!("{} 小时前", seconds / 3600),
        _ => format!("{} 天前", seconds / 86_400),
    }
}

/// clap 生成的帮助中固定的英文。各命令的说明来自源码，已经是中文。
const HELP: &[(&str, &str)] = &[
    ("Usage:", "用法："),
    ("Commands:", "命令："),
    ("Arguments:", "参数："),
    ("Options:", "选项："),
    ("[OPTIONS]", "[选项]"),
    ("<COMMAND>", "<命令>"),
    ("[COMMAND]", "[命令]"),
    ("[default: ", "[默认："),
    (
        "Print this message or the help of the given subcommand(s)",
        "显示本说明，或指定命令的说明",
    ),
    (
        "Print help (see more with '--help')",
        "显示说明（--help 显示更详细的说明）",
    ),
    (
        "Print help (see a summary with '-h')",
        "显示说明（-h 显示简要说明）",
    ),
    ("Print help", "显示说明"),
    ("Print version", "显示版本"),
    // 源码中的说明换行后，clap 用空格连接；中文标点旁不需要空格。
    ("， ", "，"),
    ("。 ", "。"),
    ("： ", "："),
    (" （", "（"),
];

/// clap 的参数错误中固定的英文。
const USAGE_ERRORS: &[(&str, &str)] = &[
    ("error: ", "错误："),
    ("tip: ", "提示："),
    ("unrecognized subcommand ", "没有这个命令："),
    ("unexpected argument ", "不认识的参数："),
    ("' found", "'"),
    ("a similar subcommand exists: ", "相近的命令："),
    ("some similar subcommands exist: ", "相近的命令："),
    ("a similar argument exists: ", "相近的参数："),
    (
        "the following required arguments were not provided:",
        "缺少必需的参数：",
    ),
    ("invalid value ", "无效的值 "),
    ("a value is required for ", "必须提供参数值："),
    (" but none was supplied", ""),
    ("the argument ", "参数 "),
    (
        " cannot be used with one or more of the other specified arguments",
        " 与其他参数冲突",
    ),
    (" cannot be used with", " 不能同时使用"),
    (" cannot be used multiple times", " 不能重复使用"),
    ("' for '", "'，用于 '"),
    ("invalid digit found in string", "应为数字"),
    (
        "For more information, try '--help'.",
        "加上 --help 查看说明。",
    ),
];

fn replace_all(text: &str, table: &[(&str, &str)]) -> String {
    table
        .iter()
        .fold(text.to_string(), |text, (from, to)| text.replace(from, to))
}

/// clap 的帮助、版本或参数错误的中文文字。
pub fn clap_text(err: &clap::Error) -> String {
    let text = replace_all(&err.render().to_string(), HELP);
    if err.use_stderr() {
        replace_all(&text, USAGE_ERRORS)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn ages_use_the_largest_unit() {
        let ages = [0, 59, 60, 3600, 200_000].map(age_text);
        assert_eq!(ages, ["刚刚", "59 秒前", "1 分钟前", "1 小时前", "2 天前"]);
    }

    #[test]
    fn errors_are_one_chinese_line() {
        let err = Err::<(), _>(io::Error::from(ErrorKind::ConnectionRefused))
            .context("无法连接 desktop")
            .unwrap_err();
        assert_eq!(error_text(&err), "无法连接 desktop：连接被拒绝");
    }
}
