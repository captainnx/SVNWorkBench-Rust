//! SVNWorkBench 可执行入口。
//!
//! 用法：`svnworkbench [工作副本目录]`；`--help`、`--version` 不需要图形环境。

use std::time::Instant;

const USAGE: &str = "\
SVNWorkBench — SVN 工作台（Rust / CPUI）

用法：
  svnworkbench [工作副本目录]

说明：
  可选参数是一个工作副本目录；阶段 1 只会把它填入“工作副本”输入框。
  环境变量：
    SVNWB_CONFIG_DIR     覆盖配置目录（默认 ~/.config/SVNWorkBench）
    SVNWB_SVN_BIN        覆盖 svn 可执行文件路径（默认优先内置客户端）
    SVNWB_THEME          启动主题名（内置或自定义主题）
    SVNWB_TRACE_STARTUP  设为任意值时，在标准错误输出去首帧耗时
";

fn main() {
    let started_at = Instant::now();
    let mut wc = None;
    for arg in std::env::args_os().skip(1) {
        let text = arg.to_string_lossy();
        match text.as_ref() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "-V" | "--version" => {
                println!("svnworkbench {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            other if other.starts_with('-') => {
                eprintln!("未知选项：{other}\n\n{USAGE}");
                std::process::exit(2);
            }
            _ => {
                if wc.is_none() {
                    wc = Some(arg.to_string_lossy().into_owned());
                } else {
                    eprintln!("只接受一个工作副本目录参数\n\n{USAGE}");
                    std::process::exit(2);
                }
            }
        }
    }

    if let Err(err) = svnwb_app::run(started_at, wc) {
        eprintln!("SVNWorkBench 启动失败：{err}");
        std::process::exit(1);
    }
}
