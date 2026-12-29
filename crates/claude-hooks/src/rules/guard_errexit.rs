//! guard-errexit: Bash ツールのコマンドに直接書いた `set -e` を止める
//!
//! Bash ツールは、渡したコマンドを `eval '…' && …` の左側で実行する。bash は `&&` の左側では errexit を無視するので、
//! `set -e` を書いてもエラーなく無効になり、失敗した後のコマンドも実行される（チェックに失敗した版を push する）。
//! `(…)`、`{ …; }`、関数の中に書いても同じ。`bash -c '…'` やヒアドキュメントで渡す子のシェルでは効くので通す。
//! 拒否の文で勧めるのは `bash -euo pipefail -c '…'` だけにする。ヒアドキュメントの本文は、ほかのルールがコマンドとして読まず（main への push なども
//! 通る）、標準入力を読むコマンドが残りの手順を飲み込んで、成功で終わることもある。

use super::Rule;
use crate::input::Input;
use crate::output::Finding;
use crate::shell::{Cmd, Shell};
use crate::unwrap::basename;

pub struct GuardErrexit;

const DENY: &str = "Bash ツールの中では、`set -e` は効きません。ツールがコマンドを `&&` の左側で実行し、bash がそこでは errexit を無視するためで、エラーも出ずに、失敗した後のコマンドまで実行されます（`(…)` や関数の中でも同じ）。\n続けてよいのが成功したときだけのコマンドは `&&` でつないでください（例: run-checks.sh > log 2>&1 && git commit … && git push）。長い手順なら、子のシェルに文字列で渡せば効きます: bash -euo pipefail -c '…'（外側に書いた `set -o pipefail` は、子のシェルに引き継がれません）。";

/// `set` の引数が errexit を有効にするか（`-e`、`-eu`、`-euo pipefail`、`-o errexit`）
fn enables_errexit(cmd: &Cmd) -> bool {
    let args: Vec<&str> = cmd.args.iter().map(|a| a.text.as_str()).collect();
    // `--` か、オプションでない語より後ろは位置引数
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
            // `+x` はほかのオプションを切るだけで、後ろの `-e` は読まれる
            if arg.starts_with('+') {
                // `+o` も `-o` と同じく、次の語がオプションの名前
                if arg.ends_with('o') {
                    rest.next();
                }
                continue;
            }
            return false;
        };
        if flags.contains('e') || (flags.ends_with('o') && rest.next() == Some(&"errexit")) {
            return true;
        }
    }
    false
}

/// 子のシェルで実行する文字列の中のコマンドか（`eval` は今のシェルで実行するので除く）
fn in_child_shell(cmd: &Cmd, commands: &[Cmd]) -> bool {
    cmd.scope.iter().any(|id| {
        commands
            .iter()
            .any(|c| c.spawns == Some(*id) && basename(&c.name) != "eval")
    })
}

impl Rule for GuardErrexit {
    fn name(&self) -> &'static str {
        "guard-errexit"
    }

    fn check(&self, _input: &Input, shell: &Shell) -> Vec<Finding> {
        let commands = shell.commands();
        let is_ignored = commands
            .iter()
            .any(|cmd| cmd.name == "set" && enables_errexit(cmd) && !in_child_shell(cmd, commands));
        if is_ignored {
            vec![Finding::Deny(DENY.to_string())]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denies(command: &str) -> bool {
        let json = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "cwd": "/",
        });
        let input = Input::parse(&json.to_string()).unwrap();
        !GuardErrexit
            .check(&input, &Shell::parse(command))
            .is_empty()
    }

    #[test]
    fn errexit_in_the_tool_shell_is_denied() {
        for command in [
            "set -e; run-checks.sh; git push",
            "cd wt && set -e; cargo test\ngit push",
            "set -euo pipefail\ncargo test | tail",
            "set -o errexit; cargo test",
            "set -o pipefail -e; cargo test",
            "set +x -e; cargo test",
            "set +o pipefail -e; cargo test",
            "(set -e; cargo test; git push)",
        ] {
            assert!(denies(command), "止めるはず: {command}");
        }
    }

    #[test]
    fn errexit_that_works_or_is_only_text_passes() {
        for command in [
            "bash -c 'set -e; cargo test; git push'",
            "bash -ec 'cargo test; git push'",
            "bash -euo pipefail -c 'cargo test | tail; git push'",
            "bash -e <<'EOF'\ncargo test\ngit push\nEOF",
            "bash <<'EOF'\nset -e\ncargo test\nEOF",
            "cat > run.sh <<'EOF'\nset -e\ncargo test\nEOF",
            "set -o pipefail; cargo test | tail",
            "set +e; cargo test",
            "set -- -e; echo \"$1\"",
            "grep -rn 'set -e' scripts",
        ] {
            assert!(!denies(command), "通すはず: {command}");
        }
    }
}
