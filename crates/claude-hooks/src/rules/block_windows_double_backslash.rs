//! block-windows-double-backslash: Windows で、Bash ツールの書き換えで bash の結果が変わるバックスラッシュの並びを止める
//!
//! Windows の Bash ツールは、コマンドの文字列のバックスラッシュの並び（2 つ以上）を、`"` の直前のものを除き、bash に
//! 渡す前に 2 つごとに 1 つにする（`a\\b` は `a\b`、`a\\\b` と `a\\\\b` は `a\\b`。`c\\"d` はそのまま）。hook には
//! 書いたとおりに届き、bash には書き換えた後で届くので、bash の引用の規則では防げない: 引用符つきのヒアドキュメント
//! （`<<'EOF'`）、引用符なしのヒアドキュメント、`python -c`、単引用符の引数のどれでも書き換わる。Windows のパスを含む
//! Python の文字列（`'C:\\Users'` が `'C:\Users'` になり unicodeescape で落ちる）や、ファイルに書いた本文が崩れる。
//!
//! 止めるのは、書き換えで bash の結果が変わる並びだけ。1 つだけのバックスラッシュと `"` の直前の並びは書き換わらない。
//! 二重引用符の文字列と引用符なしのヒアドキュメントの本文の地の文（展開とコマンド置換の外）の、ちょうど 2 つの並びは、
//! bash が特別に読む文字（`$`、`` ` ``、改行。Git Bash が落とす CR も）の前でなければ、1 つにされても bash が同じ 1 つにするので通す
//! （`grep "foo\\|bar"`）。地の文かは tree-sitter の木で決め（`Shell::literal_at`）、木に構文の誤りがあるときと、
//! ヒアドキュメントの本文が bash の読む本文（`Shell::heredocs`）と合わないとき、本文が重なるとき、本文の中のコマンド
//! 置換とバッククォートの中（その中の二重引用符の文字列も）は通さない。手で引用を追う走査にしない（#437 の採らなかった
//! 案）。引用符の外のコマンド置換とバッククォートの中の二重引用符の文字列は地の文に数える（そこでも bash は 2 つを
//! 1 つにし、ほかのバックスラッシュを残す）。コメントは 2 つでも止める（tree-sitter は
//! エスケープした空白の後の `#` をコメントと読む）。バックスラッシュと改行（行の継続）がどこかにあれば、どの並びも通さない
//! （bash は行をつなぐが、tree-sitter と `Shell::heredocs` はつながない）。
//! Windows でない機械では止めない（Linux の Bash ツールは確かめていない）。エスケープは置かない（止めるときは、
//! 書いたとおりに届かないことが決まっている）。止めずに入力を書き換えて並びを倍にしない（hook の後の書き換えは、
//! Bash ツールの公開されない挙動に頼る。直ると、倍にした並びがそのまま届いて壊れる。#437）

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

/// bash が読むヒアドキュメントの本文 1 つの、原文の中の位置
struct Body {
    /// 本文（閉じの行を除く）
    text: Range<usize>,
    /// 区切りを引用したか（本文を bash が読まない）
    quoted: bool,
}

/// 原文の中の位置を決められるヒアドキュメントの本文。`bash -c` の文字列の中のもの（位置が原文の外）は除く
fn heredoc_bodies(shell: &Shell) -> Vec<Body> {
    let src = shell.src();
    let base = src.as_ptr() as usize;
    // 文字列の全体が原文の中にあるときだけ位置にする（隣の割り当ての文字列を原文の終わりと取り違えない）
    let offset = |s: &str| {
        (s.as_ptr() as usize)
            .checked_sub(base)
            .filter(|o| *o < src.len() && o + s.len() <= src.len())
    };
    shell
        .heredocs()
        .iter()
        .filter_map(|span| {
            let line = offset(span.line)?;
            // 閉じの行で終わるコマンド（末尾の改行が無い）の rest は、原文の外の空の文字列
            let resume = if span.rest.is_empty() {
                src.len()
            } else {
                offset(span.rest)?
            };
            let start = (line + span.line.len() + 1).min(resume);
            // 閉じの行の始まり（その前の改行の次）。閉じの行が多バイトの文字で終わりうるので、バイトで探す
            let end = src.as_bytes()[..resume.saturating_sub(1)]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(start, |i| i + 1)
                .max(start);
            Some(Body {
                text: start..end,
                quoted: span.heredoc.quoted,
            })
        })
        .collect()
}

/// bash が二重引用符の中と引用符なしのヒアドキュメントで、バックスラッシュの後ろを特別に読む文字（`"` は書き換わらない
/// ので除く）。None はコマンドの終わり。CR は、Git Bash が落とすので、後ろの改行か `"` の前と同じに数える
fn special_after_backslash(c: Option<u8>) -> bool {
    matches!(c, None | Some(b'$' | b'`' | b'\n' | b'\r'))
}

/// Windows の Bash ツールの書き換えで、bash の結果が変わる並びがあるか
fn changes_result(shell: &Shell) -> bool {
    let runs = runs(shell.src().as_bytes());
    // ほとんどのコマンドは書き換わる並びを持たないので、ヒアドキュメントの本文は並びがあるときだけ読む
    if runs.is_empty() {
        return false;
    }
    // bash はバックスラッシュと改行を消して行をつなぐ（閉じの行、`$(`、`${` がつながる）が、tree-sitter と
    // Shell::heredocs はつながないので、木の引用の範囲は bash と食い違いうる。どこにあってもどの並びも通さない
    let src = shell.src().as_bytes();
    if src.windows(2).any(|w| w == b"\\\n") || src.windows(3).any(|w| w == b"\\\r\n") {
        return true;
    }
    let bodies = heredoc_bodies(shell);
    // 木のヒアドキュメントに bash の読む本文の決まらないもの（tree-sitter だけが閉じと読む行、本文の中の入れ子）が
    // あると、木の引用の範囲は bash と食い違いうるので、どの並びも通さない
    if shell.heredoc_redirect_count() != bodies.len() {
        return true;
    }
    runs.into_iter()
        .any(|(at, n, next)| !same_after_rewrite(shell, &bodies, at..at + n, next))
}

/// 書き換わる並び（at..at+n。次の文字は next）を 1 つにされても、bash が同じ結果にするか
fn same_after_rewrite(shell: &Shell, bodies: &[Body], run: Range<usize>, next: Option<u8>) -> bool {
    if run.len() != 2 || special_after_backslash(next) {
        return false;
    }
    // bash の読む本文が 2 つ以上重なれば（tree-sitter が `EOF ` の行で先に閉じ、後ろを別のヒアドキュメントと読んだ）、
    // 内側は bash には外側の本文の文字で、木の読み方は bash と食い違うので通さない
    let mut containing = bodies.iter().filter(|b| b.text.contains(&run.start));
    let body = containing.next();
    if containing.next().is_some() || body.is_some_and(|b| b.quoted) {
        return false;
    }
    match (shell.literal_at(run.clone()), body) {
        (Literal::DoubleQuoted, None) => true,
        // 木の本文が bash の読む本文と同じところから始まるときだけ。tree-sitter は本文の最初の空白と空の行を本文に
        // 入れないので、その間が空白だけなら同じ本文
        (Literal::HeredocBody(tree_body), Some(body)) => {
            tree_body.start >= body.text.start
                && shell.src().as_bytes()[body.text.start..tree_body.start]
                    .iter()
                    .all(u8::is_ascii_whitespace)
                && run.end <= body.text.end
        }
        _ => false,
    }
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

const DENY: &str = r#"コマンドに、Windows の Bash ツールが書き換えて bash の結果が変わるバックスラッシュの並びがあります。Bash ツールは、" の直前でないバックスラッシュの並びを、bash に渡す前に 2 つごとに 1 つにします（\\ が \ に。単引用符、引用符つきのヒアドキュメント <<'EOF'、引用符の外、$(…) の中のどれでも）。書いたとおりに届かず、Windows のパスを含む Python の文字列（'C:\\Users' が 'C:\Users' になり unicodeescape で落ちる）や、ファイルに書いた本文が崩れるので止めます（二重引用符の文字列と引用符なしのヒアドキュメントの本文の地の文の 2 つは、$ ` 改行 CR の前でなく、コマンドに構文の誤りが無く、どのヒアドキュメントも本文の範囲を決められれば、bash も 1 つにするので止めません）。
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

    #[test]
    fn an_unquoted_heredoc_body_reads_like_double_quotes() {
        assert!(!changes("cat <<EOF\nfoo\\\\|bar\nEOF"));
        assert!(changes("cat <<EOF\nC:\\\\\\\\Users\nEOF"));
        assert!(changes("cat <<EOF\na\\\\$HOME\nEOF"));
        assert!(changes("cat <<'EOF'\nfoo\\\\|bar\nEOF"));
        assert!(changes(
            "git commit -F - <<EOF\nfoo\\\\|bar\nEOF\necho 'a\\\\b'"
        ));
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
            "echo a",
        ] {
            assert!(!changes(src), "{src}");
        }
    }

    /// 二重引用符の中でも、展開（`${…}`）とコマンド置換（`case` の `)` を含む）の中は、bash が引用符の外と同じに読む
    #[test]
    fn a_run_inside_an_expansion_in_double_quotes_changes_the_result() {
        for src in [
            r#"p='C:\Users/x'; echo "${p//\\//}""#,
            r#"x="$(case a in a) printf '%s' 'a\\b';; esac)""#,
            "cat <<EOF\n$(printf '%s' 'a\\\\b')\nEOF",
        ] {
            assert!(changes(src), "{src}");
        }
    }

    /// 本文の位置を決められないヒアドキュメントと、コメントらしく見える語の中は、二重引用符の中として通さない
    #[test]
    fn a_run_whose_quoting_is_not_certain_is_not_passed() {
        for src in [
            "cat <<A <<'B'\nx\nA\nprint(\"C:\\\\Users\")\nB",
            "echo \\ #'a\\\\b'",
            "# a\\\\b\necho a",
        ] {
            assert!(changes(src), "{src}");
        }
    }

    /// 区切りが ASCII でないヒアドキュメントは、tree-sitter が構文の誤りとして読むので、本文の 2 つも通さない（閉じの
    /// 行が多バイトの文字で終わっても panic しない）
    #[test]
    fn a_heredoc_with_a_non_ascii_delimiter_is_not_passed() {
        assert!(changes("cat <<終\nfoo\\\\|bar\n終"));
        assert!(changes("cat <<'終'\nC:\\\\Users\n終"));
    }

    /// 引用符なしのヒアドキュメントの本文の $(…) の中の、区切りを引用したヒアドキュメントは、内側の本文で読む
    #[test]
    fn a_quoted_heredoc_nested_in_an_unquoted_body_is_not_passed() {
        assert!(changes("cat <<EOF\n$(cat <<'Q'\na\\\\b\nQ\n)\nEOF"));
        assert!(changes(
            "git commit -F - <<EOF\nmsg $(cat <<'X'\nC:\\\\Users\nX\n)\nEOF"
        ));
    }

    /// Git Bash は CR を落とすので、CR の前の 2 つは、改行か閉じの " の前の 2 つになる
    #[test]
    fn a_run_before_a_carriage_return_changes_the_result() {
        assert!(changes("echo \"a\\\\\r\"\r\necho b"));
        assert!(changes("cat <<EOF\na\\\\\r\nEOF"));
    }

    /// tree-sitter は本文の最初の空白と空の行を本文に入れないが、bash の読む本文と同じ本文として読む
    #[test]
    fn an_unquoted_body_starting_with_blank_space_reads_like_double_quotes() {
        for src in [
            "cat <<EOF\n  foo\\\\|bar\nEOF",
            "cat <<EOF\n\nfoo\\\\|bar\nEOF",
            "cat <<-EOF\n\tfoo\\\\|bar\n\tEOF",
        ] {
            assert!(!changes(src), "{src}");
        }
    }

    /// bash が閉じと読まない行（後ろに空白のある区切り）で tree-sitter が本文を終えても、後ろの行を二重引用符の
    /// 文字列として通さない
    #[test]
    fn a_heredoc_that_bash_does_not_close_is_not_passed() {
        assert!(changes("cat <<'EOF'\nx\nEOF \necho \"C:\\\\Users\""));
    }

    /// tree-sitter が `EOF ` の行で閉じ、bash が後の `EOF` で閉じるとき、bash の本文の中の並びを木の読み方で通さない
    #[test]
    fn a_body_that_bash_closes_later_than_tree_sitter_is_read_as_bash_reads_it() {
        assert!(changes("cat <<'EOF'\nx\nEOF \necho \"C:\\\\Users\"\nEOF"));
        assert!(changes("cat <<EOF\nx\nEOF \necho \"C:\\\\Users\"\nEOF"));
    }

    /// bash の読む本文が重なるとき（木が先に閉じた本文の後ろに、木だけがヒアドキュメントと読むものがある）、内側の本文は
    /// bash には外側の本文の文字なので、内側の読み方で通さない
    #[test]
    fn overlapping_bodies_are_not_passed() {
        assert!(changes(
            "cat <<EOF\nx\nEOF \necho '$(' ; cat <<EOF2\nfoo\\\\|bar\nEOF2\necho ')'\nEOF"
        ));
    }

    /// bash はバックスラッシュと改行を消して行をつなぐ（閉じの行、`$(`、`${` がつながる）が、tree-sitter と
    /// Shell::heredocs はつながない。どこかにバックスラッシュと改行があれば通さない
    #[test]
    fn a_backslash_newline_anywhere_is_not_passed() {
        for src in [
            "cat <<EOF\na\\\nEOF\necho '$(echo ' \"foo\\\\|bar\" ')'\nEOF",
            "echo \"$\\\n(printf '%s' 'a\\\\b')\"",
            "cat <<EOF\n$\\\n(printf '%s' 'a\\\\b')\nEOF",
            "cat <<-EOF\n\ta\\\n\tEOF\necho '$(echo ' \"foo\\\\|bar\" ')'\nEOF",
            "echo \"$\\\r\n{p//\\\\//}\"",
        ] {
            assert!(changes(src), "{src}");
        }
    }

    #[test]
    fn an_unclosed_quote_does_not_pass_a_run_read_as_double_quoted() {
        assert!(changes(r#"echo "a\\b"'"#));
        assert!(changes("echo \"a\\\\b"));
    }
}
