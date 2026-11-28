//! block-windows-double-backslash: Windows で、Bash ツールの書き換えで bash の結果が変わるバックスラッシュの並びを止める
//!
//! Windows の Bash ツールは、コマンドの文字列のバックスラッシュの並び（2 つ以上）を、`"` の直前のものを除き、bash に
//! 渡す前に 2 つごとに 1 つにする（`a\\b` は `a\b`、`a\\\b` と `a\\\\b` は `a\\b`。`c\\"d` はそのまま）。hook には
//! 書いたとおりに届き、bash には書き換えた後で届くので、bash の引用の規則では防げない: 引用符つきのヒアドキュメント
//! （`<<'EOF'`）、引用符なしのヒアドキュメント、`python -c`、単引用符の引数のどれでも書き換わる。Windows のパスを含む
//! Python の文字列（`'C:\\Users'` が `'C:\Users'` になり unicodeescape で落ちる）や、ファイルに書いた本文が崩れる。
//!
//! 書き換わる並びは止める。通すのは、二重引用符の文字列の地の文（tree-sitter の木で決める。展開 `${…}` の中の文字列は
//! 数えない。`Literal::DoubleQuoted`）の、ちょうど 2 つで、bash が特別に読む文字（`$`、`` ` ``、改行）の前でないものだけ（`grep "foo\\|bar"`。1 つに
//! されても bash が同じ 1 つにする）。コマンドに構文の誤り、ヒアドキュメント（`<<`）、`#`、CR、行の継続（バックスラッシュ
//! と改行）、`$"…"`（原文で翻訳を引く）のどれかがあれば、それも通さない: そこで tree-sitter の引用の範囲は
//! bash と食い違う（区切りの中の `\`、エスケープした空白の後の `#`、Git Bash が落とす CR、bash がつなぐ行。引用符
//! なしのヒアドキュメントの本文も同じ理由で通さない。試して捨てた読み方は #437）。Windows でない機械では止めない
//! （Linux の Bash ツールは確かめていない）。エスケープは置かない（止めるときは、書いたとおりに届かないことが
//! 決まっている）。止めずに入力を書き換えて並びを倍にしない（hook の後の書き換えは、Bash ツールの公開されない挙動に
//! 頼る。直ると、倍にした並びがそのまま届いて壊れる。#437）

use std::ops::Range;

use super::Rule;
use crate::input::Input;
use crate::output::Finding;
use crate::shell::{Literal, Shell};

pub struct BlockWindowsDoubleBackslash;

impl Rule for BlockWindowsDoubleBackslash {
    fn name(&self) -> &'static str {
        "block-windows-double-backslash"
    }

    fn check(&self, _input: &Input, shell: &Shell) -> Vec<Finding> {
        if cfg!(windows) && changes_result(shell) {
            vec![Finding::Deny(DENY.to_string())]
        } else {
            Vec::new()
        }
    }
}

/// bash が二重引用符の中で、バックスラッシュの後ろを特別に読む文字（`"` は書き換わらないので除く）。None はコマンドの
/// 終わり
fn special_after_backslash(c: Option<u8>) -> bool {
    matches!(c, None | Some(b'$' | b'`' | b'\n'))
}

/// tree-sitter の引用の範囲が bash と食い違いうる構文（ヒアドキュメント、`#`、CR、行の継続）があるか（`$"…"` は
/// `Shell::literal_at` が見る）
fn quoting_may_be_misread(src: &[u8]) -> bool {
    src.windows(2).any(|w| w == b"<<" || w == b"\\\n")
        || src.iter().any(|b| matches!(b, b'#' | b'\r'))
}

/// Windows の Bash ツールの書き換えで、bash の結果が変わる並びがあるか
fn changes_result(shell: &Shell) -> bool {
    let src = shell.src().as_bytes();
    let runs = runs(src);
    if runs.is_empty() {
        return false;
    }
    if quoting_may_be_misread(src) {
        return true;
    }
    runs.into_iter()
        .any(|(at, n, next)| !same_after_rewrite(shell, at..at + n, next))
}

/// 書き換わる並び（次の文字は next）を 1 つにされても、bash が同じ結果にするか
fn same_after_rewrite(shell: &Shell, run: Range<usize>, next: Option<u8>) -> bool {
    run.len() == 2
        && !special_after_backslash(next)
        && shell.literal_at(run) == Literal::DoubleQuoted
}

/// Bash ツールが書き換える並び（2 つ以上で、`"` の直前でない）の（位置, 長さ, 次の文字）
fn runs(src: &[u8]) -> Vec<(usize, usize, Option<u8>)> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < src.len() {
        if src[i] != b'\\' {
            i += 1;
            continue;
        }
        let n = src[i..].iter().take_while(|c| **c == b'\\').count();
        let next = src.get(i + n).copied();
        if n >= 2 && next != Some(b'"') {
            found.push((i, n, next));
        }
        i += n;
    }
    found
}

const DENY: &str = r#"コマンドに、Windows の Bash ツールが書き換えて bash の結果が変わるバックスラッシュの並びがあります。Bash ツールは、" の直前でないバックスラッシュの並びを、bash に渡す前に 2 つごとに 1 つにします（\\ が \ に。単引用符、ヒアドキュメント <<'EOF' と <<EOF、引用符の外、$(…) の中のどれでも）。書いたとおりに届かず、Windows のパスを含む Python の文字列（'C:\\Users' が 'C:\Users' になり unicodeescape で落ちる）や、ファイルに書いた本文が崩れるので止めます（二重引用符の中の 2 つは、$ ` 改行の前でなく、展開 ${…} の中の文字列でなく、コマンドにヒアドキュメント、#、CR、行の継続、$"…"、構文の誤りが無ければ、bash も 1 つにするので止めません）。
代わりに:
- バックスラッシュを含むスクリプトやメッセージは、Write でファイルに書いてから、ファイルで渡す（python <ファイル>、git commit -F <ファイル>。Write はバックスラッシュを書いたとおりに残します）
- Windows のパスは / で区切る（C:/Users/...。Python も Git Bash も受けます）
- 正規表現などでバックスラッシュが 1 つ要るだけなら、1 つで書く（1 つは書いたとおりに届きます）"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(src: &str) -> bool {
        changes_result(&Shell::parse(src))
    }

    #[test]
    fn a_run_outside_double_quotes_changes_the_result() {
        for src in [
            r"echo 'a\\b'",
            r"echo a\\b",
            r"echo 'a\\\b'",
            r"echo $'a\\b'",
            r"sed 's/\\/\//g' f",
            r#"python -c 'print(r"C:\\Users")'"#,
            "python - <<'EOF'\nprint(r'C:\\\\Users')\nEOF",
            "echo `printf 'a\\\\b'`",
        ] {
            assert!(changes(src), "{src}");
        }
    }

    #[test]
    fn a_run_in_double_quotes_changes_the_result_before_a_special_character_or_when_longer() {
        for src in [
            r#"echo "a\\$HOME""#,
            r#"echo "a\\`date`""#,
            r#"echo "a\\\x""#,
            r#"echo "a\\\\x""#,
            "echo \"a\\\\\nb\"",
            r#"x="$(grep 'a\\b' f)""#,
            r#"x="$(echo "$(printf a\\b)")""#,
        ] {
            assert!(changes(src), "{src}");
        }
    }

    /// 二重引用符の中でも、展開（`${…}`）とコマンド置換（`case` の `)` を含む）の中は、bash が引用符の外と同じに読む
    #[test]
    fn a_run_inside_an_expansion_in_double_quotes_changes_the_result() {
        for src in [
            r#"p='C:\Users/x'; echo "${p//\\//}""#,
            r#"x="$(case a in a) printf '%s' 'a\\b';; esac)""#,
            // 展開の中の二重引用符の文字列は、bash が二重引用符の中と読まない
            r#"echo "${x:+"C:\\Users"}""#,
            r#"echo "${u:-"a\\b"}""#,
            r#"echo ${u:-"${v:-"a\\b"}"}"#,
            r#"x="$(echo "${u:-"a\\b"}")""#,
            // $"…" は、バックスラッシュを含む原文で翻訳を引く
            r#"echo $"a\\b""#,
            r#"echo $"x$(echo "a\\b")""#,
        ] {
            assert!(changes(src), "{src}");
        }
    }

    #[test]
    fn runs_that_reach_bash_unchanged_or_mean_the_same_pass() {
        for src in [
            r"echo 'a\b'",
            r"grep '\.' f",
            r#"printf '%s\n' 'c\\"d'"#,
            r#"bash -c "echo \\\"hi\\\"""#,
            r#"grep -n "foo\\|bar" f"#,
            r#"python -c "print(r'C:\\Users')""#,
            r#"echo "a\\.b" "$(echo x)" "c\\d""#,
            r#"x="$(echo "a\\b")""#,
            "echo a",
        ] {
            assert!(!changes(src), "{src}");
        }
    }

    /// ヒアドキュメント、コメント（`#`）、CR、行の継続があるコマンドは、tree-sitter の引用の範囲が bash と食い違い
    /// うる（区切りの中の `\`、エスケープした空白の後の `#`、Git Bash が落とす CR、bash がつなぐ行）ので、二重引用符の
    /// 中の 2 つも通さない
    #[test]
    fn a_command_whose_quoting_tree_sitter_may_misread_is_not_passed() {
        for src in [
            "cat <<EOF\nfoo\\\\|bar\nEOF",
            "cat <<EOF\n  foo\\\\|bar\nEOF",
            "python - <<EOF\nprint('C:\\\\Users')\nEOF",
            "cat <<EOF\n$(printf '%s' 'a\\\\b')\nEOF",
            "cat <<EOF\n$(cat <<'Q'\na\\\\b\nQ\n)\nEOF",
            "cat <<A <<'B'\nx\nA\nprint(\"C:\\\\Users\")\nB",
            "cat <<'EOF'\nx\nEOF \necho \"C:\\\\Users\"\nEOF",
            "cat <<'EO\\F'\nx\nEOF\necho \"C:\\\\y\"\nEO\\F",
            "cat <<'終'\nC:\\\\Users\n終",
            "echo \\ #'\necho \"C:\\\\y\"\n#'",
            "echo a\r#'\necho \"C:\\\\y\"\n#'",
            "# a\\\\b\necho a",
            "echo \"$\r(echo 'C:\\\\y')\"",
            "echo \"x\\\r\" \"'C:\\\\y'\" \"\\\r\"",
            "echo \"a\\\\\r\"\r\necho b",
            "echo \"$\\\n(printf '%s' 'a\\\\b')\"",
            "echo \"$\\\r\n{p//\\\\//}\"",
        ] {
            assert!(changes(src), "{src:?}");
        }
    }

    #[test]
    fn an_unclosed_quote_does_not_pass_a_run_read_as_double_quoted() {
        assert!(changes(r#"echo "a\\b"'"#));
        assert!(changes("echo \"a\\\\b"));
    }
}
