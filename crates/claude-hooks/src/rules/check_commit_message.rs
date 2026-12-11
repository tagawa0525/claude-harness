//! check-commit-message: `git commit -m/-F` のメッセージを、実行の前に commit-msg の hook と同じ検査で判定する
//!
//! commit-msg の git hook（crate::git_hook）は、件名が Conventional Commits でないか 72 文字を超えるか、本文に
//! 崩れた日本語の語があるコミットを拒む。git の順で pre-commit（マージを終える commit では数分の品質チェック）の
//! 後に走り、拒まれても同じコマンドの `;` や改行の後のコマンドは古い HEAD のまま走る。pre-commit からは `-m` の
//! 本文が読めず、git の hook の順も変えられないので、Claude のツール呼び出しの前に走るこのルールで、commit-msg が
//! 呼ぶのと同じ検査（`ja-terms commit-msg`。crates/ja-terms の src/main.rs の commit_msg と src/message.rs。store のパスは
//! package.nix が包んで渡す）に、commit-msg に渡るのと同じメッセージを渡す（ADR-0073、ADR-0085）。
//!
//! 対象は本文を持つ形（`-m` / `--message`、`-F` / `--file`）。commit-msg を呼ばない形（`-n` / `--no-verify`、
//! `--dry-run`）、ほかのコミットからメッセージを作る形（`-c` / `-C`、`--fixup`、`--squash`）、commit-msg が検査しない
//! 所（[`commit_msg_skips`]）は対象外。判定できないとき（シェルが展開する本文、読めないファイル、ヒアドキュメントの
//! 無い `-F -`、検査を起動できないか検査が失敗した）は、理由をユーザーに見せて通す（ADR-0033。commit-msg が同じ検査で
//! 止める）。同じコマンドの前段が `-F` のファイルを書きうるときは、書いた後の内容を判定できないので止める（#489）。
//! エスケープは設けない（メッセージを直せば通る）

use super::Rule;
use super::check_merge_body_ja_terms::{
    JA_TERMS, Undecided, Vars, commit_msg_skips, earlier_steps_note, earlier_writer_reason,
    file_path, heredoc_expands, ja_terms, literal,
};
use crate::git;
use crate::git_args::{Item, items_with_values};
use crate::input::Input;
use crate::output::{Finding, notice};
use crate::shell::{self, Arg, Cmd, Shell};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct CheckCommitMessage;

/// メッセージを判定できない理由
#[derive(Debug, PartialEq)]
pub(super) enum Unknown {
    /// `-m` / `-F` の値（git merge と同じ読み方）
    Value(Undecided),
    /// 標準入力のメッセージ（`-F -`）を、同じコマンドのヒアドキュメントから取れない
    Stdin,
}

/// メッセージを決めるオプション（commit-msg を呼び、メッセージを `-m` か `-F` で渡す形だけ）
struct Form<'a> {
    /// `-m` の値と、値を書いた引数（順に。`--no-message` はそれまでを消す）
    messages: Vec<(&'a str, &'a Arg)>,
    /// `-F` の値と、値を書いた引数（git と同じく最後のもの）
    file: Option<(&'a str, &'a Arg)>,
    /// `--cleanup` の値（最後のもの）
    cleanup: Option<&'a str>,
}

/// 本文を `-m` か `-F` で渡し、commit-msg が呼ばれる形か。commit-msg を呼ばない形（`-n` / `--no-verify`。後ろの
/// `--verify` が打ち消す。`--dry-run`）、ほかのコミットからメッセージを作る形（`-c` / `-C`、`--fixup`、`--squash`）、
/// git が止める形（`-m` と `-F` の両方）、本文の無い形（エディタ）は None
fn form(args: &[Arg]) -> Option<Form<'_>> {
    let mut form = Form {
        messages: Vec::new(),
        file: None,
        cleanup: None,
    };
    let (mut no_verify, mut no_commit, mut elsewhere) = (false, false, false);
    for (item, value) in items_with_values("commit", args) {
        match (item, value) {
            (Item::Short('m') | Item::Long("--message"), Some(v)) => form.messages.push(v),
            (Item::Long("--no-message"), _) => form.messages.clear(),
            (Item::Short('F') | Item::Long("--file"), Some(v)) => form.file = Some(v),
            (Item::Long("--cleanup"), Some((v, _))) => form.cleanup = Some(v),
            (Item::Short('n') | Item::Long("--no-verify"), _) => no_verify = true,
            (Item::Long("--verify"), _) => no_verify = false,
            (Item::Long("--dry-run"), _) => no_commit = true,
            (
                Item::Short('c' | 'C')
                | Item::Long("--reuse-message" | "--reedit-message" | "--fixup" | "--squash"),
                _,
            ) => elsewhere = true,
            _ => {}
        }
    }
    let one_source = form.messages.is_empty() != form.file.is_none();
    (one_source && !no_verify && !no_commit && !elsewhere).then_some(form)
}

/// commit-msg に渡るメッセージを組み立てる（builtin/commit.c）: `-m` は値の後に改行を追加し、2 つ目からは前に空行を
/// 挟む（opt_parse_m）。`-F -` は標準入力、ほかの `-F` は dir からの相対のファイル（`~` は HOME）。git は
/// commit-msg の前に、`--cleanup=verbatim` でなければ行末の空白と先頭と末尾の空行を除いて続く空行を 1 つにする
/// （strbuf_stripspace）。# の行は `--cleanup=strip` でも commit-msg の後で除くので、ここでは残す
fn build(form: &Form, cmd: &Cmd, dir: &Path, vars: &Vars) -> Result<String, Unknown> {
    let raw = match form.file {
        Some((value, arg)) => {
            let path = file_path(value, arg, vars).map_err(Unknown::Value)?;
            if is_stdin(&path) {
                let heredoc = cmd.stdin_heredoc.as_ref().ok_or(Unknown::Stdin)?;
                if !heredoc.quoted && heredoc_expands(&heredoc.body) {
                    return Err(Unknown::Value(Undecided::Expanded("-F -")));
                }
                heredoc.body.clone()
            } else {
                std::fs::read_to_string(shell::resolve(&shell::home(), dir, &path))
                    .map_err(|_| Unknown::Value(Undecided::Unreadable(path)))?
            }
        }
        None => {
            let mut buf = String::new();
            for (value, arg) in &form.messages {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&literal(value, arg, "-m").map_err(Unknown::Value)?);
                if !buf.ends_with('\n') {
                    buf.push('\n');
                }
            }
            buf
        }
    };
    Ok(match form.cleanup {
        Some("verbatim") => raw,
        _ => stripspace(&raw),
    })
}

/// git の標準入力を指す `-F` の値。hook のプロセスの標準入力は hook の入力（JSON）なので、ファイルとして読まず、
/// 同じコマンドのヒアドキュメントから取る
fn is_stdin(path: &str) -> bool {
    matches!(path, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")
}

/// git の strbuf_stripspace: 行末の空白（ASCII）を除き、空の行の続きは 1 つにし、先頭と末尾の空の行を除く
fn stripspace(text: &str) -> String {
    let mut out = String::new();
    let mut blank = false;
    for line in text.split('\n') {
        let line = line.trim_end_matches(|c: char| c.is_ascii_whitespace());
        if line.is_empty() {
            blank = true;
            continue;
        }
        if blank && !out.is_empty() {
            out.push('\n');
        }
        blank = false;
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `ja-terms commit-msg` の結果
#[derive(Debug, PartialEq)]
pub(super) enum Verdict {
    Pass,
    /// 規約に反する。検査の出力
    Reject(String),
    /// 検査を起動できない、または検査が失敗した。理由
    Failed(String),
}

/// commit-msg と同じく、メッセージをファイルで `ja-terms commit-msg` に渡す。実行する場所はコマンドの行き先。
/// git merge のルールも使う
pub(super) fn run_check(check: &str, dir: &Path, message: &str) -> Verdict {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "claude-hooks-commit-msg-{}-{seq}",
        std::process::id()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut f| f.write_all(message.as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Verdict::Failed(format!(
            "メッセージを {} に書けません（{e}）",
            path.display()
        ));
    }
    let out = Command::new(check)
        .arg("commit-msg")
        .arg(&path)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output();
    let _ = std::fs::remove_file(&path);
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            return Verdict::Failed(format!(
                "{check} を起動できません（{e}。Nix を使わない機械では claude-harness の README の「Nix を使わずに入れる」の手順で ~/.claude/bin に入れる）"
            ));
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    match out.status.code() {
        Some(0) => Verdict::Pass,
        // 何を直すかを示せない拒否は、止めずに判定できなかった理由にする（commit-msg が同じ検査で止める）
        Some(1) if text.trim().is_empty() => Verdict::Failed(format!(
            "{check} commit-msg が理由を出さずに 1 で終わりました"
        )),
        Some(1) => Verdict::Reject(text.trim().to_string()),
        _ => Verdict::Failed(format!(
            "{check} が失敗しました（{}）: {}",
            out.status,
            text.trim()
        )),
    }
}

/// 規約に反するメッセージを止める文言。`earlier` は [`earlier_steps_note`]
fn deny_reason(output: &str, earlier: &str) -> String {
    format!(
        "git commit のメッセージが、commit-msg の hook と同じ検査に通りません:\n{output}\n\
         上の ❌ の行のとおりにメッセージを直してから、もう一度実行してください。このまま実行すると、pre-commit の検査\
         （マージを終える commit では数分の品質チェック）の後で commit-msg の hook が同じ検査で拒み、同じコマンドで\
         commit の後に `;` や改行でつないだコマンドは、コミットされていない古い HEAD のまま走ります（拒まれた commit の\
         後の品質チェックが古い HEAD で通ったと出たことと、続けた git commit --amend が既定ブランチのマージコミットを\
         書き換えたことがあります）{earlier}"
    )
}

impl CheckCommitMessage {
    /// `check` は ja-terms のパス（無ければ判定できない）。`global_hooks` は dir で見た
    /// グローバルの core.hooksPath
    fn check_with(
        &self,
        input: &Input,
        shell: &Shell,
        check: Option<&str>,
        global_hooks: &dyn Fn(&Path) -> Option<String>,
    ) -> Vec<Finding> {
        let mut out = Vec::new();
        let vars = shell.literal_vars();
        for cmd in shell.commands() {
            let Some(("commit", args)) = cmd.git_subcommand() else {
                continue;
            };
            let Some(form) = form(args) else {
                continue;
            };
            let dir = shell.target_dir(cmd, &input.cwd);
            if commit_msg_skips(&dir, global_hooks(&dir)) {
                continue;
            }
            let files: Vec<String> = form
                .file
                .iter()
                .filter_map(|(v, a)| file_path(v, a, &vars).ok())
                .filter(|v| !is_stdin(v))
                .collect();
            if let Some(reason) =
                earlier_writer_reason(shell, cmd, &input.cwd, &dir, "commit", &files)
            {
                out.push(Finding::Deny(reason));
                continue;
            }
            let Some(check) = check else {
                notice(format!(
                    "check-commit-message: ja-terms のパス（環境変数 {JA_TERMS}）が無いので、git commit のメッセージを判定していません（Linux では nix のラッパーが渡す。cargo で直接ビルドしたものは検査しない）"
                ));
                continue;
            };
            let message = match build(&form, cmd, &dir, &vars) {
                Ok(m) => m,
                Err(why) => {
                    let why = match why {
                        Unknown::Value(Undecided::Expanded(opt)) => {
                            format!("{opt} の値はシェルが展開する")
                        }
                        Unknown::Value(Undecided::Unreadable(p)) => format!("-F {p} を読めない"),
                        Unknown::Stdin => {
                            "-F - の標準入力を、同じコマンドのヒアドキュメントから取れない"
                                .to_string()
                        }
                    };
                    notice(format!(
                        "check-commit-message: git commit のメッセージを判定していません（{why}）"
                    ));
                    continue;
                }
            };
            match run_check(check, &dir, &message) {
                Verdict::Pass => {}
                Verdict::Reject(output) => out.push(Finding::Deny(deny_reason(
                    &output,
                    &earlier_steps_note(shell, cmd, "commit"),
                ))),
                Verdict::Failed(why) => notice(format!(
                    "check-commit-message: git commit のメッセージを判定していません: {why}"
                )),
            }
        }
        out
    }
}

impl Rule for CheckCommitMessage {
    fn name(&self) -> &'static str {
        "check-commit-message"
    }

    fn check(&self, input: &Input, shell: &Shell) -> Vec<Finding> {
        let check = ja_terms();
        self.check_with(input, shell, check.as_deref(), &|dir| {
            git::git(dir, &["config", "--global", "--get", "core.hooksPath"])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::TempDir;
    #[cfg(unix)]
    use super::super::test_util::{git, git_init, global_hooks, write_fake_command};
    use super::*;
    #[cfg(unix)]
    use crate::output::{NOTICES_LOCK as NOTICES, take_notices};

    /// ja-terms の代わり。`commit-msg` とメッセージのファイルを受け、隣の `seen` にコピーする。件名（最初の行）に
    /// 「長すぎ」があれば commit-msg の形の ❌ を出して 1 で、「理由無し」なら何も出さずに 1 で、「失敗」があれば 2 で終わる（規則の実物は
    /// tests/commit-message.sh と nix/tests/commit-msg-conventions.sh が確かめる）
    #[cfg(unix)]
    const FAKE_CHECK: &str = r#"#!/bin/sh
[ $# -eq 2 ] && [ "$1" = commit-msg ] || exit 3
cp "$2" "$(dirname "$0")/seen"
case "$(head -n 1 "$2")" in
  *長すぎ*) echo "❌ 件名が 72 文字を超えています (73 文字): $(head -n 1 "$2")"; exit 1 ;;
  *失敗*) echo "boom" >&2; exit 2 ;;
  *理由無し*) exit 1 ;;
esac
exit 0
"#;

    /// 偽の ja-terms。Windows はシバンの sh のスクリプトを実行ファイルとして起動できないので、sh の偽物を使うテストは Unix だけで流す（ADR-0083）
    #[cfg(unix)]
    struct Fake {
        dir: TempDir,
        path: String,
    }

    #[cfg(unix)]
    impl Fake {
        fn new(tag: &str) -> Fake {
            let dir = TempDir::new(tag);
            git_init(&dir.0);
            let path = dir.0.join("ja-terms");
            write_fake_command(&path, FAKE_CHECK, &["probe", "x"]);
            Fake {
                path: path.to_string_lossy().into_owned(),
                dir,
            }
        }

        /// リポジトリ（偽の検査の隣）で検査する
        fn check(&self, command: &str) -> Vec<Finding> {
            check_in(command, &self.dir.0, Some(&self.path))
        }

        /// 偽の検査が受け取ったメッセージ
        fn seen(&self) -> Option<String> {
            std::fs::read_to_string(self.dir.0.join("seen")).ok()
        }
    }

    #[cfg(unix)]
    fn check_in(command: &str, cwd: &Path, check: Option<&str>) -> Vec<Finding> {
        let json = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "cwd": cwd,
        });
        let input = Input::parse(&json.to_string()).unwrap();
        CheckCommitMessage.check_with(&input, &Shell::parse(command), check, &global_hooks)
    }

    /// コマンドの最初の git commit のメッセージ（dir で読む）
    fn message_in(src: &str, dir: &Path) -> Result<Option<String>, Unknown> {
        let shell = Shell::parse(src);
        let cmd = shell
            .commands()
            .iter()
            .find(|c| matches!(c.git_subcommand(), Some(("commit", _))))
            .unwrap();
        let (_, args) = cmd.git_subcommand().unwrap();
        let vars = shell.literal_vars();
        form(args).map(|f| build(&f, cmd, dir, &vars)).transpose()
    }

    fn message(src: &str) -> Result<Option<String>, Unknown> {
        message_in(src, Path::new("."))
    }

    fn some(s: &str) -> Result<Option<String>, Unknown> {
        Ok(Some(s.to_string()))
    }

    #[cfg(unix)]
    fn only_deny(findings: &[Finding]) -> String {
        match findings {
            [Finding::Deny(r)] => r.clone(),
            _ => panic!("deny が 1 件のはず"),
        }
    }

    /// xlc の記録にある件名（73 文字。2026-11-06 00:18 JST に commit-msg が拒み、後段の品質チェックが古い HEAD で
    /// 通ったと出した）の代わりに、偽の検査が拒む件名
    #[cfg(unix)]
    const LONG: &str = "docs(plans): 長すぎる件名";

    #[test]
    fn message_joins_m_options_as_paragraphs_like_git() {
        assert_eq!(
            message("git commit -m 'feat: a' -m 'b'"),
            some("feat: a\n\nb\n")
        );
        assert_eq!(message("git commit -m'feat: a'"), some("feat: a\n"));
        assert_eq!(message("git commit --message='feat: a'"), some("feat: a\n"));
        assert_eq!(
            message("git commit -m 'x' --no-message -m 'feat: a'"),
            some("feat: a\n")
        );
    }

    #[test]
    fn message_strips_spaces_like_git_before_commit_msg() {
        // git 2.55 で、ローカルの commit-msg に渡ったファイルを見て確かめた形（2026-11-06）: 行末の空白、先頭と末尾の
        // 空行を除き、続く空行を 1 つにする。# の行は残す
        assert_eq!(
            message("git commit -m '\n\nfeat: a  \n\n\n\nbody\t\n\n# c\n'"),
            some("feat: a\n\nbody\n\n# c\n")
        );
        assert_eq!(
            message("git commit --cleanup=verbatim -m '\nfeat: v  '"),
            some("\nfeat: v  \n")
        );
        // # の行は --cleanup=strip でも commit-msg の後で除かれる（commit-msg には残る）
        assert_eq!(
            message("git commit --cleanup=strip -m 'feat: a' -m '# c' -m 'b'"),
            some("feat: a\n\n# c\n\nb\n")
        );
    }

    #[test]
    fn message_keeps_lines_of_double_quoted_m_option() {
        // 本文の長い二重引用符のメッセージ（件名は 13 文字）。改行を落とすと全体が件名になる
        assert_eq!(
            message(
                "git commit -m \"chore: relock\n\nRelock the stages after the rebase onto main so that dvc status is clean.\n\nClaude-Session: https://example\""
            ),
            some(
                "chore: relock\n\nRelock the stages after the rebase onto main so that dvc status is clean.\n\nClaude-Session: https://example\n"
            )
        );
    }

    #[test]
    fn message_reads_heredoc_in_m_option() {
        assert_eq!(
            message("git commit -m \"$(cat <<'EOF'\nfeat: a\n\nbody $X\nEOF\n)\""),
            some("feat: a\n\nbody $X\n")
        );
    }

    #[test]
    fn message_from_unquoted_heredoc_with_backslash_is_undecided() {
        // bash は区切りをクォートしないヒアドキュメントで、`\` と改行を除いて 1 行につなぐ（件名が変わる）
        assert_eq!(
            message("git commit -F - <<EOF\nfeat: a \\\nb\nEOF\n"),
            Err(Unknown::Value(Undecided::Expanded("-F -")))
        );
        // 区切りをクォートすれば本文はそのまま
        assert_eq!(
            message("git commit -F - <<'EOF'\nfeat: a \\\nb\nEOF\n"),
            some("feat: a \\\nb\n")
        );
    }

    #[test]
    fn message_reads_stdin_heredoc_for_file_dash() {
        assert_eq!(
            message("git add a && git commit -q -F - <<'EOF'\nfeat: a\n\nbody $X\nEOF\ngit log -1"),
            some("feat: a\n\nbody $X\n")
        );
        assert_eq!(
            message("git commit --file=- <<EOF\nfeat: a\nEOF\n"),
            some("feat: a\n")
        );
        // hook の標準入力は hook の入力の JSON で、git の標準入力ではない
        for path in ["/dev/stdin", "/dev/fd/0", "/proc/self/fd/0"] {
            assert_eq!(
                message(&format!("git commit -F {path} <<'EOF'\nfeat: a\nEOF\n")),
                some("feat: a\n"),
                "{path}"
            );
        }
    }

    #[test]
    fn message_from_stdin_is_undecided_without_a_literal_heredoc() {
        assert_eq!(
            message("printf 'feat: a\\n' | git commit -F -"),
            Err(Unknown::Stdin)
        );
        assert_eq!(
            message("git commit -F - <<EOF\nfeat: $X\nEOF\n"),
            Err(Unknown::Value(Undecided::Expanded("-F -")))
        );
    }

    #[test]
    fn message_reads_file_relative_to_dir() {
        let dir = TempDir::new("file");
        std::fs::write(dir.0.join("msg.txt"), "\nfeat: x   \nbody\n\n\n").unwrap();
        assert_eq!(
            message_in("git commit -F msg.txt", &dir.0),
            some("feat: x\nbody\n")
        );
        assert_eq!(
            message("git commit -F /nonexistent/msg.txt"),
            Err(Unknown::Value(Undecided::Unreadable(
                "/nonexistent/msg.txt".to_string()
            )))
        );
    }

    #[test]
    fn message_absent_for_forms_without_own_message() {
        for src in [
            "git commit",
            "git commit -a",
            "git commit -m 'feat: a' -F msg.txt",
            "git commit -C HEAD -m 'feat: a'",
            "git commit --fixup=HEAD -m 'feat: a'",
            "git commit --squash HEAD -m 'feat: a'",
            "git commit -c HEAD",
            "git commit -n -m 'feat: a'",
            "git commit --no-verify -m 'feat: a'",
            "git commit --dry-run -m 'feat: a'",
        ] {
            assert_eq!(message(src), Ok(None), "{src}");
        }
        assert_eq!(
            message("git commit --no-verify --verify -m 'feat: a'"),
            some("feat: a\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn denies_long_subject_in_stdin_heredoc_with_reason() {
        let fake = Fake::new("stdin");
        let cmd = format!(
            "git add docs/plans/m4-depletion.md && git commit -q -F - <<'EOF'\n{LONG}\n\n本文\n\nRefs: #0190\nEOF\ngit log --oneline -1 && run-checks.sh; echo \"rc=$?\""
        );
        let r = only_deny(&fake.check(&cmd));
        assert_eq!(
            fake.seen().unwrap(),
            format!("{LONG}\n\n本文\n\nRefs: #0190\n")
        );
        // 検査の出力と、理由（後段が古い HEAD で走る）と修正方法
        assert!(r.contains("❌ 件名が 72 文字を超えています"), "{r}");
        assert!(r.contains("古い HEAD"), "{r}");
        assert!(r.contains("直してから"), "{r}");
    }

    #[cfg(unix)]
    #[test]
    fn denies_long_subject_in_m_heredoc() {
        let fake = Fake::new("mheredoc");
        let cmd =
            format!("git commit -q -m \"$(cat <<'EOF'\n{LONG}\n\n本文\nEOF\n)\" && git log -1");
        assert!(only_deny(&fake.check(&cmd)).contains("❌"));
    }

    #[cfg(unix)]
    #[test]
    fn denies_long_subject_in_double_quoted_multiline_message() {
        let fake = Fake::new("mdouble");
        let cmd = format!("git commit -q -m \"{LONG}\n\n本文\n\nRefs: #0190\" && git log -1");
        assert!(only_deny(&fake.check(&cmd)).contains("❌"));
        assert_eq!(
            fake.seen().unwrap(),
            format!("{LONG}\n\n本文\n\nRefs: #0190\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn checks_commit_under_cd_and_git_c() {
        let fake = Fake::new("dirs");
        let d = fake.dir.0.display();
        for cmd in [
            format!("cd {d} && git commit -m '{LONG}'"),
            format!("git -C {d} commit -m '{LONG}'"),
        ] {
            let findings = check_in(&cmd, Path::new("/"), Some(&fake.path));
            assert!(only_deny(&findings).contains("❌"), "{cmd}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn checks_commit_that_concludes_a_merge() {
        // マージのコンフリクトの後に git commit で終える形（MERGE_HEAD がある）も、同じ commit-msg が走る
        let fake = Fake::new("merge-head");
        std::fs::write(fake.dir.0.join(".git/MERGE_HEAD"), "0".repeat(40) + "\n").unwrap();
        assert!(only_deny(&fake.check(&format!("git commit -m '{LONG}'"))).contains("❌"));
    }

    #[cfg(unix)]
    #[test]
    fn allows_message_the_check_passes() {
        let _guard = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
        take_notices();
        let fake = Fake::new("ok");
        assert!(
            fake.check("git commit -q -m 'feat: a' && git log -1")
                .is_empty()
        );
        assert_eq!(fake.seen().unwrap(), "feat: a\n");
        assert!(take_notices().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ignores_commit_without_message_and_other_commands() {
        let fake = Fake::new("none");
        assert!(fake.check("git commit").is_empty());
        assert!(
            fake.check(&format!("git merge --no-ff feat/a -m '{LONG}'"))
                .is_empty()
        );
        assert!(
            fake.check(&format!("echo \"git commit -m '{LONG}'\""))
                .is_empty()
        );
        assert_eq!(fake.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn ignores_repositories_where_commit_msg_does_not_check() {
        let fake = Fake::new("fork");
        git(
            &fake.dir.0,
            &["remote", "add", "upstream", "https://example.invalid/x.git"],
        );
        assert!(fake.check(&format!("git commit -m '{LONG}'")).is_empty());
        let other = Fake::new("own-hooks");
        git(&other.dir.0, &["config", "core.hooksPath", ".githooks"]);
        assert!(other.check(&format!("git commit -m '{LONG}'")).is_empty());
        assert_eq!(fake.seen(), None);
        assert_eq!(other.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn reports_undecidable_message_and_check() {
        let _guard = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
        let fake = Fake::new("undecided");
        for (cmd, why) in [
            ("git commit -m \"$MSG\"", "-m の値はシェルが展開する"),
            ("printf x | git commit -F -", "-F - の標準入力"),
            (
                "git commit -F /nonexistent/m.txt",
                "-F /nonexistent/m.txt を読めない",
            ),
            ("git commit -m 'feat: 失敗'", "boom"),
        ] {
            take_notices();
            assert!(fake.check(cmd).is_empty(), "{cmd}");
            let notices = take_notices();
            assert!(
                notices
                    .iter()
                    .any(|n| n.contains("check-commit-message") && n.contains(why)),
                "{cmd}: {notices:?}"
            );
        }
        take_notices();
        assert!(check_in(&format!("git commit -m '{LONG}'"), &fake.dir.0, None).is_empty());
        assert!(
            take_notices()
                .iter()
                .any(|n| n.contains("CLAUDE_HOOKS_JA_TERMS"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn denies_message_file_written_earlier_in_the_same_command() {
        let fake = Fake::new("written");
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: 前の内容\n").unwrap();
        for prefix in [
            "cat > msg.txt <<'EOF'\nfeat: a\nEOF\n",
            "sed -i 's/a/b/' ./msg.txt && ",
            "printf 'feat: a\\n' >> msg.txt; ",
            "cat <<'EOF' > msg.txt\nfeat: a\nEOF\n",
        ] {
            let cmd = format!("{prefix}git commit -F msg.txt");
            let r = only_deny(&fake.check(&cmd));
            assert!(r.contains("分けて"), "{cmd}: {r}");
            assert!(r.contains("-F -"), "{cmd}: {r}");
        }
        assert_eq!(fake.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn denies_message_file_written_through_a_variable_earlier() {
        // 前段がシェルの変数で書いたパス（値は同じ呼び出しの代入で字面のまま決まる）も、-F の値と同じファイルとして比べる
        let fake = Fake::new("var-written");
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: 前の内容\n").unwrap();
        let d = fake.dir.0.display();
        for prefix in [
            format!("S={d}; cat > $S/msg.txt <<'EOF2'\nfeat: a\nEOF2\n"),
            format!("S={d}; sed -i '1s/.*/feat: b/' $S/msg.txt; "),
        ] {
            let cmd = format!("{prefix}git commit -q -F {d}/msg.txt");
            let r = only_deny(&fake.check(&cmd));
            assert!(r.contains("分けて"), "{cmd}: {r}");
        }
        assert_eq!(fake.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn reads_message_file_named_through_a_variable() {
        // -F の値が、同じ呼び出しの代入で字面のまま決まる変数なら、展開したパスのファイルを読む
        let fake = Fake::new("var-file");
        let d = fake.dir.0.display();
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: a\n").unwrap();
        assert!(
            fake.check(&format!("S={d}; git commit -F $S/msg.txt"))
                .is_empty()
        );
        assert_eq!(fake.seen().unwrap(), "feat: a\n");
    }

    #[cfg(unix)]
    #[test]
    fn denies_variable_named_message_file_written_earlier() {
        let fake = Fake::new("var-file-written");
        let d = fake.dir.0.display();
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: 前の内容\n").unwrap();
        let cmd =
            format!("S={d}; cat > {d}/msg.txt <<'EOF2'\nfeat: a\nEOF2\ngit commit -F $S/msg.txt");
        let r = only_deny(&fake.check(&cmd));
        assert!(r.contains("分けて"), "{r}");
        assert_eq!(fake.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn denies_message_file_that_an_earlier_command_only_reads() {
        // 読むだけの前段も、書きうるものと区別しない（本文を直接渡せば通る）
        let fake = Fake::new("read-earlier");
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: a\n").unwrap();
        for prefix in ["test -f msg.txt && ", "cat msg.txt; "] {
            let cmd = format!("{prefix}git commit -F msg.txt");
            let r = only_deny(&fake.check(&cmd));
            assert!(r.contains("分けて"), "{cmd}: {r}");
        }
        assert_eq!(fake.seen(), None);
    }

    #[cfg(unix)]
    #[test]
    fn reads_message_file_that_no_earlier_command_writes() {
        let fake = Fake::new("unwritten");
        std::fs::write(fake.dir.0.join("msg.txt"), "feat: a\n").unwrap();
        assert!(
            fake.check("git add a.txt > log.txt && git commit -F msg.txt")
                .is_empty()
        );
        assert_eq!(fake.seen().unwrap(), "feat: a\n");
    }

    #[cfg(unix)]
    #[test]
    fn denial_says_to_rerun_from_the_earlier_steps_that_did_not_run() {
        // 拒むとコマンド全体が止まり、前段の git add も走らない。git commit だけを実行し直すと
        // no changes added to commit で失敗する（#435）
        let fake = Fake::new("earlier");
        std::fs::write(fake.dir.0.join("msg.txt"), format!("{LONG}\n")).unwrap();
        for prefix in ["git add a.txt && ", "git add a.txt; ", "git add a.txt\n"] {
            let cmd = format!("{prefix}git commit -q -F msg.txt");
            let r = only_deny(&fake.check(&cmd));
            assert!(r.contains("❌"), "{cmd}: {r}");
            assert!(
                r.contains("前段（git add）も実行されていません"),
                "{cmd}: {r}"
            );
            assert!(r.contains("前段から実行し直して"), "{cmd}: {r}");
        }
        // 前段の案内は、直す理由（このまま実行すると拒まれる）の後に置き、理由がやり直しを指すと読ませない
        let r = only_deny(&fake.check("git add a.txt && git commit -q -F msg.txt"));
        let (reason, note) = (
            r.find("このまま実行すると").unwrap(),
            r.find("前段").unwrap(),
        );
        assert!(reason < note, "{r}");
        // cd は前段に挙げないが、実行し直すときに取り除かせない（呼び出しごとに cwd が戻るスレッドがある）
        let d = fake.dir.0.display();
        let cmd = format!("cd {d} && git add a.txt && git commit -q -F msg.txt");
        let r = only_deny(&check_in(&cmd, Path::new("/"), Some(&fake.path)));
        assert!(r.contains("前段（git add）"), "{r}");
        assert!(r.contains("cd があれば、それも付けて"), "{r}");
    }

    #[cfg(unix)]
    #[test]
    fn denial_without_earlier_steps_does_not_mention_them() {
        let fake = Fake::new("lone");
        std::fs::write(fake.dir.0.join("msg.txt"), format!("{LONG}\n")).unwrap();
        let d = fake.dir.0.display();
        // cd は作業の前段に数えない（実行し直す git commit を同じディレクトリで実行すれば足りる）
        for (cmd, cwd) in [
            ("git commit -q -F msg.txt".to_string(), fake.dir.0.as_path()),
            (
                format!("cd {d} && git commit -q -F msg.txt"),
                Path::new("/"),
            ),
        ] {
            let r = only_deny(&check_in(&cmd, cwd, Some(&fake.path)));
            assert!(r.contains("❌"), "{cmd}: {r}");
            assert!(!r.contains("前段"), "{cmd}: {r}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_rejection_without_a_reason_is_undecided() {
        // 何を直すかを示せないので、止めずに判定できなかった理由を出す（commit-msg が同じ検査で止める）
        let _lock = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
        take_notices();
        let fake = Fake::new("no-reason");
        assert!(fake.check("git commit -m '理由無し'").is_empty());
        assert!(!take_notices().is_empty());
    }
}
