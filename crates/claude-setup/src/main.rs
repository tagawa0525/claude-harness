//! claude-setup: ハーネスを Claude Code の設定に配布する設置のコマンド（ADR-0084）
//!
//! 使い方:
//!
//! - `claude-setup sync [<ソースのリポジトリ>] [--site <環境の層> | --try-site <ディレクトリ> | --no-site]`: ハーネスの claude を ~/.claude に同期し、
//!   環境の層を重ねる（[`sync`]。ADR-0111）
//! - `claude-setup settings --static <JSON> [--pre-tool-use <バイナリ>] [--stop <バイナリ>] [--user-prompt-submit <バイナリ>] [--legacy <ファイル名>]...`:
//!   ~/.claude/settings.json に静的な設定を重ね、ハーネスの hook を登録する（[`settings`]）
//! - `claude-setup git-hooks --bin <claude-hooks>`: グローバルの git hook を置き、core.hooksPath を向ける（[`git_hooks`]）
//! - `claude-setup git-attributes --from <ファイル>`: git のグローバルの attributes を置く（[`git_attributes`]）
//!
//! 終了コード: 0 = 済んだ、1 = 止めた（理由は標準エラー）、2 = 使い方の誤り

mod git_attributes;
mod git_hooks;
mod settings;
mod sync;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "Usage: claude-setup sync [source-repo] [--site <site-repo> | --try-site <dir> | --no-site]
       claude-setup settings --static <json> [--pre-tool-use <binary>] [--stop <binary>] [--user-prompt-submit <binary>] [--legacy <file-name>]...
       claude-setup git-hooks --bin <claude-hooks>
       claude-setup git-attributes --from <file>";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let help = |a: &OsString| a == "--help" || a == "-h";
    if matches!(args.as_slice(), [h] if help(h)) || matches!(args.as_slice(), [_, h] if help(h)) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some(home) = sync::home() else {
        eprintln!("❌ ホームのディレクトリが分かりません（HOME、Windows では USERPROFILE）");
        return ExitCode::from(1);
    };
    match args.split_first() {
        Some((command, rest)) if command == "sync" => {
            let Some((source, site)) = sync_options(rest) else {
                return usage();
            };
            match sync::run(&home, source, site) {
                Ok(()) => ExitCode::SUCCESS,
                Err(sync::Stop(lines)) => fail(&lines),
            }
        }
        Some((command, rest)) if command == "settings" => {
            let Some(options) = settings_options(rest) else {
                return usage();
            };
            match settings::run(&home, &options) {
                Ok(()) => {
                    println!("✅ settings.json を更新しました");
                    ExitCode::SUCCESS
                }
                Err(line) => fail(&[line]),
            }
        }
        Some((command, rest)) if command == "git-hooks" => {
            let [flag, bin] = rest else {
                return usage();
            };
            if flag != "--bin" {
                return usage();
            }
            match git_hooks::run(&home, &bin.to_string_lossy()) {
                Ok(()) => {
                    println!("✅ git hook を置き、core.hooksPath を向けました");
                    ExitCode::SUCCESS
                }
                Err(line) => fail(&[line]),
            }
        }
        Some((command, rest)) if command == "git-attributes" => {
            let [flag, from] = rest else {
                return usage();
            };
            if flag != "--from" {
                return usage();
            }
            match git_attributes::run(&home, Path::new(from)) {
                Ok(()) => {
                    println!("✅ git のグローバルの attributes を置きました");
                    ExitCode::SUCCESS
                }
                Err(line) => fail(&[line]),
            }
        }
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn fail(lines: &[String]) -> ExitCode {
    for line in lines {
        eprintln!("{line}");
    }
    ExitCode::from(1)
}

/// sync の引数（ソースは 0 か 1 つ。--site <層>、--try-site <ディレクトリ>、--no-site はどれか 1 つ）
fn sync_options(args: &[OsString]) -> Option<(Option<&Path>, sync::Site<'_>)> {
    let (mut source, mut site) = (None, sync::Site::Recorded);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = match arg.to_str() {
            Some("--site") => {
                // 空の値（未設定の変数）と、次のオプションを層の場所と読まない
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                sync::Site::Use(Path::new(value))
            }
            Some("--try-site") => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                sync::Site::Try(Path::new(value))
            }
            Some("--no-site") => sync::Site::Forget,
            _ if source.is_none() => {
                source = Some(Path::new(arg));
                continue;
            }
            _ => return None,
        };
        if !matches!(site, sync::Site::Recorded) {
            return None;
        }
        site = next;
    }
    Some((source, site))
}

/// settings の引数（--static は 1 つ要る。どのオプションも値を 1 つ取る）
fn settings_options(args: &[OsString]) -> Option<settings::Options> {
    let (mut statics, mut pre_tool_use, mut stop, mut user_prompt_submit, mut legacy) =
        (None, None, None, None, Vec::new());
    let mut args = args.iter();
    while let Some(option) = args.next() {
        let value = args.next()?;
        match option.to_str()? {
            "--static" => statics = Some(PathBuf::from(value)),
            "--pre-tool-use" => pre_tool_use = Some(value.to_string_lossy().into_owned()),
            "--stop" => stop = Some(value.to_string_lossy().into_owned()),
            "--user-prompt-submit" => {
                user_prompt_submit = Some(value.to_string_lossy().into_owned())
            }
            "--legacy" => legacy.push(value.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    Some(settings::Options {
        statics: statics?,
        pre_tool_use,
        stop,
        user_prompt_submit,
        legacy,
    })
}
