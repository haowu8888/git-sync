//! 终端输出的样式。颜色只在终端中出现：[`println!`](crate::ui::println) 等会在输出到文件或
//! 管道、设置了 `NO_COLOR` 时去掉颜色，并兼容旧版 Windows 终端。
//!
//! 颜色的含义：绿色正常，黄色需要留意，红色出错，青色是可以运行的命令或正在进行，
//! 灰色是次要信息。含义都同时用文字写出，不只靠颜色区分。

pub use anstream::{eprintln, print, println};
use comfy_table::presets::{ASCII_FULL_CONDENSED, UTF8_FULL_CONDENSED};
use comfy_table::{ContentArrangement, ContentLineStyle, LineStyle, Table, TableStyle};

/// 实线边框，只有表头下面有横线。
const SOLID: TableStyle = UTF8_FULL_CONDENSED
    .header_lines(ContentLineStyle::new('│', '│', '│'))
    .header_separator(LineStyle::new('├', '─', '┼', '┤'))
    .content_lines(ContentLineStyle::new('│', '│', '│'));

// 旧版 Windows 终端的中文字体没有 ✓ 和 ✗。
const DONE: &str = if cfg!(windows) { "√" } else { "✓" };
const FAILED: &str = if cfg!(windows) { "×" } else { "✗" };

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    Good,
    Busy,
    Warn,
    Bad,
    Off,
}

fn paint(code: &str, text: &str) -> String {
    format!("\x1b[{code}m{text}\x1b[0m")
}

pub fn bold(text: &str) -> String {
    paint("1", text)
}

pub fn dim(text: &str) -> String {
    paint("90", text)
}

pub fn green(text: &str) -> String {
    paint("32", text)
}

pub fn yellow(text: &str) -> String {
    paint("33", text)
}

pub fn red(text: &str) -> String {
    paint("31", text)
}

pub fn cyan(text: &str) -> String {
    paint("36", text)
}

/// 标题，例如 `机器`。
pub fn title(text: &str) -> String {
    paint("1", text)
}

/// 左侧的标签，补齐到 `columns` 列。
pub fn label(text: &str, columns: usize) -> String {
    dim(&pad(text, columns))
}

/// 一个状态：圆点和着色的文字。括号中的补充说明是灰色，其中的命令是青色。
pub fn state(tone: Tone, text: &str) -> String {
    let (code, dot) = match tone {
        Tone::Good => ("32", "●"),
        Tone::Busy => ("36", "●"),
        Tone::Warn => ("33", "●"),
        Tone::Bad => ("31", "●"),
        Tone::Off => ("90", "○"),
    };
    let (main, more) = text.split_at(text.find('（').unwrap_or(text.len()));
    let more = match more {
        "" => String::new(),
        more if commands(more) != more => commands(more),
        more => dim(more),
    };
    format!("{}{more}", paint(code, &format!("{dot} {main}")))
}

/// 操作成功。
pub fn done(text: &str) {
    println!("{} {}", green(DONE), commands(text));
}

/// 多项操作中的一项失败。
pub fn failed(text: &str) {
    eprintln!("{} {}", red(FAILED), commands(text));
}

/// 需要用户留意或处理的事。
pub fn note(text: &str) {
    println!("{} {}", yellow("!"), commands(text));
}

/// 命令以错误结束。
pub fn error(text: &str) {
    eprintln!("{}{}", paint("1;31", "错误："), commands(text));
}

/// 把 `text` 中的 `gitsync …` 命令标成青色。命令到中文或右括号为止，但包括
/// `<机器>` 这样的参数。
pub fn commands(text: &str) -> String {
    const NAME: &str = "gitsync ";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(NAME) {
        let (before, command) = rest.split_at(at);
        out.push_str(before);
        let mut inside = false;
        let end = command
            .find(|c: char| {
                match c {
                    '<' | '[' => inside = true,
                    '>' | ']' => inside = false,
                    _ => {}
                }
                !inside && !(c.is_ascii() && !matches!(c, ')' | '`' | '\n' | '\x1b'))
            })
            .unwrap_or(command.len());
        let end = command[..end].trim_end().len().max(NAME.len());
        let (command, after) = command.split_at(end);
        // “gitsync 传输”和“gitsync 0.7.0”不是命令。
        if command[NAME.len()..].starts_with(|c: char| c.is_ascii_lowercase()) {
            out.push_str(&cyan(command));
        } else {
            out.push_str(command);
        }
        rest = after;
    }
    out + rest
}

/// 给已翻译的 clap 帮助或参数错误加上颜色，并按中文的实际宽度重新对齐。
pub fn help(text: &str) -> String {
    // 命令或选项：缩进，之后是两个以上空格和说明。
    fn item(line: &str) -> Option<(&str, &str)> {
        let start = line.len() - line.trim_start().len();
        let at = start + line[start..].find("  ")?;
        (start > 0).then(|| (&line[..at], line[at..].trim_start()))
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = Vec::new();
    // 每一段（连续的命令或选项）单独对齐。
    let mut columns = 0;
    for (n, line) in lines.iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if let Some((name, about)) = item(line) {
            if n == 0 || item(lines[n - 1]).is_none() {
                let block = lines[n..].iter().map_while(|line| item(line));
                columns = block.map(|(name, _)| width(name)).max().unwrap_or(0);
            }
            out.push(format!("{}  {about}", cyan(&pad(name, columns))));
        } else if let Some(rest) = line.strip_prefix("错误：") {
            out.push(format!("{}{rest}", paint("1;31", "错误：")));
        } else if let Some(rest) = line.trim_start().strip_prefix("提示：") {
            out.push(format!("{}{}{rest}", &line[..indent], green("提示：")));
        } else if let Some(rest) = line.strip_prefix("用法：") {
            out.push(format!("{}{}", title("用法："), cyan(rest)));
        } else if indent == 0 && line.ends_with('：') {
            out.push(title(line));
        } else if indent > 0 {
            out.push(cyan(line));
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

/// 状态中的结论，不含后面的说明，用于表格。
pub fn brief(text: &str) -> &str {
    let end = text.find(['（', '：', '，']).unwrap_or(text.len());
    &text[..end]
}

/// 本机在表格中的名字。
pub fn own_name(machine: &str) -> String {
    format!("{}（本机）", bold(machine))
}

/// 本机 IP 在表格中的写法。
pub fn own_ip() -> String {
    match crate::address::own() {
        Some(ip) => ip.to_string(),
        None => dim("未知"),
    }
}

/// 带边框的表格；单元格可以带颜色。在终端中太宽时自动换行。
pub fn table(headers: &[&str], rows: Vec<Vec<String>>) -> String {
    // 旧版 Windows 终端的中文字体把线条和圆点画成两列宽，表格会错位。
    let modern = |name| std::env::var_os(name).is_some();
    let ascii = cfg!(windows) && !modern("WT_SESSION") && !modern("TERM_PROGRAM");
    render_table(headers, rows, None, ascii)
}

fn render_table(
    headers: &[&str],
    rows: Vec<Vec<String>>,
    columns: Option<u16>,
    ascii: bool,
) -> String {
    let mut table = Table::new();
    table
        .load_style(if ascii { ASCII_FULL_CONDENSED } else { SOLID })
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(headers.iter().map(|text| title(text)));
    if let Some(columns) = columns {
        table.set_width(columns);
    }
    for row in rows {
        table.add_row(row.into_iter().map(|text| match ascii {
            true => text.replace('●', "*").replace('○', "-"),
            false => text,
        }));
    }
    table.to_string()
}

/// `text` 在终端中占的列数：中文等宽字符占两列。
pub fn width(text: &str) -> usize {
    text.chars()
        .map(|c| if c >= '\u{2e80}' { 2 } else { 1 })
        .sum()
}

/// 补齐到 `columns` 列；`text` 可以带颜色。
pub fn pad(text: &str, columns: usize) -> String {
    format!(
        "{text}{}",
        " ".repeat(columns.saturating_sub(width(&plain(text))))
    )
}

/// 去掉颜色后的文字。
pub fn plain(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

/// 标准输出是否使用颜色；用于日志。
pub fn colors() -> bool {
    anstream::AutoStream::choice(&std::io::stdout()) != anstream::ColorChoice::Never
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_found_in_chinese_text() {
        let found = |text: &str| -> Vec<String> {
            let marked = commands(text);
            assert_eq!(plain(&marked), text);
            let parts = marked.split("\x1b[36m").skip(1);
            parts
                .map(|p| p.split('\x1b').next().unwrap().to_string())
                .collect()
        };
        assert_eq!(found("暂无（gitsync pair）"), ["gitsync pair"]);
        assert_eq!(
            found("未关联（gitsync link <机器> <目录>）"),
            ["gitsync link <机器> <目录>"]
        );
        assert_eq!(
            found("请运行 gitsync stop 或 gitsync update"),
            ["gitsync stop", "gitsync update"]
        );
        assert!(found("gitsync 传输；gitsync 0.7.0；gitsync ").is_empty());
    }

    #[test]
    fn columns_line_up_with_chinese_labels() {
        assert_eq!(width("允许 IP"), 7);
        assert_eq!(width(&pad("本机", 10)), 10);
        assert_eq!(pad("abc", 2), "abc");
    }

    #[test]
    fn tables_line_up_and_fit_the_terminal() {
        let table = |columns, ascii| {
            let row = |cells: [&str; 3]| cells.map(str::to_string).to_vec();
            let rows = vec![
                row(["1", &state(Tone::Good, "运行中"), "/code/project"]),
                row(["", &state(Tone::Bad, "冲突"), &dim("/w")]),
                row(["2", &state(Tone::Off, "已停止"), "/目录"]),
            ];
            let headers = ["编号", "状态", "目录"];
            plain(&render_table(&headers, rows, columns, ascii))
        };
        let wide = table(None, false);
        assert!(
            wide.contains("│ 1    │ ● 运行中 │ /code/project │"),
            "{wide}"
        );
        assert!(
            wide.contains("│      │ ● 冲突   │ /w            │"),
            "{wide}"
        );
        assert!(
            wide.contains("│ 2    │ ○ 已停止 │ /目录         │"),
            "{wide}"
        );
        for table in [wide, table(Some(30), false), table(Some(30), true)] {
            let columns = width(table.lines().next().unwrap());
            assert!(columns == 35 || columns <= 30, "{table}");
            assert!(table.lines().all(|line| width(line) == columns), "{table}");
        }
        assert!(table(None, true).contains("| * 运行中 |"));
    }

    #[test]
    fn help_lines_up_by_display_width() {
        let text =
            "用法：gitsync [选项]\n\n选项：\n  -C <目录>     仓库目录\n  -h, --help  显示说明";
        let want = "用法：gitsync [选项]\n\n选项：\n  -C <目录>   仓库目录\n  -h, --help  显示说明";
        assert_eq!(plain(&help(text)), want);
    }

    #[test]
    fn states_are_also_written_in_words() {
        let text = state(Tone::Off, "已停止（gitsync start）");
        assert_eq!(plain(&text), "○ 已停止（gitsync start）");
    }
}
