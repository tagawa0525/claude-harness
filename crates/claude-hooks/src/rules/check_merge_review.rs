//! check-merge-review: 既定ブランチへのローカルの git merge の本文に、最後にレビューのラウンドを回した HEAD と指摘ごとの行を
//! 求め、その HEAD より後のコミットが挙動を変えないものだけかを確かめる
//!
//! GitHub の PR はローカルレビューの記録（PR のコメント）を pre-merge-check が head と照らすが、ローカルのマージには
//! PR が無い。記録をマージの本文に置き、履歴に残す（ADR-0070）。本文の形:
//!
//! - `Reviewed: <hash>` の行がちょうど 1 つ（7〜64 桁の小文字の 16 進。最後のレビューのラウンドを回した HEAD）
//! - 指摘ごとの行（`再現: …`、`再現なし: …`、`再現なし → #<番号>…`、`前提が誤り: …`、`抜け道: …`）か `指摘なし` の行が
//!   1 つ以上
//!
//! 行の先頭の空白と箇条の印（`- `、`* `）は除いて読む。本文の決まらない形（エディタ、シェルが展開する値、読めない
//! `-F`）は止める（check-merge-body-ja-terms と違い、後ろに同じ検査をする git の hook が無い）。
//!
//! その hash がブランチの先端の祖先で、既定ブランチの祖先でないことを求める。止めるのはここまで（レビューを 1 度も
//! 受けていないマージと、記録の形の誤り）で、どれも安く確かめられ判断が要らない。hash から先端までに、挙動を変えない
//! もの（スキルと hook の文書と ADR を除く `.md`、`dvc.lock` と `.dvc`、hash の付け替えだけの変更）でないファイルが
//! あれば、止めずにそのファイルを additionalContext で伝える（その変更にもう 1 ラウンド回すかは、修正の大きさと危険から
//! モデルが決める）。対象と中断・再開の扱いは guard-git-merge と同じ

use super::Rule;
use super::check_merge_body_ja_terms::{Undecided, merge_message};
use super::pre_git_merge_check::{default_branch_merges, merge_source};
use crate::git;
use crate::input::Input;
use crate::output::Finding;
use crate::shell::Shell;
use std::path::Path;

pub struct CheckMergeReview;

/// 伝える文に示す、挙動を変えるファイルの先頭の件数
const SHOWN_FILES: usize = 10;

/// 本文に書く形。拒否の文言が示す
const FORM: &str = "本文に次の行を書いてください（行の先頭の空白と `- ` は付けてよい）:\n\
  Reviewed: <最後にレビューのラウンドを回した HEAD の hash（7〜64 桁）>\n\
  指摘ごとに 1 行: 再現: <テスト名 | 手順 | 出典> / 再現なし: <指摘の要旨> / 前提が誤り: <確かめた事実> / 抜け道: <理由>\n\
  （直さない指摘を別のトピックとして issue にしたときは、再現なし: の代わりに 再現なし → #<issue の番号>: <指摘の要旨>）\n\
  どのラウンドにも指摘が無ければ: 指摘なし\n\
  （行は先頭の語で読むので、文の中に括弧で入れた「（再現: …）」は行として読まれません。1 件を 1 行にして、その語で始めます）\n\
どの head をレビューし、指摘をどう分けたかをマージの履歴に残し、その head より後に挙動を変えるコミットが無いかを確かめるためです。\
直さない指摘は issue に集めず、要旨を本文の 1 行に残します（直さない指摘を集めた issue は読み返す場面が無く、issue の一覧を埋めるためです）。\
レビューを回していなければ、先に /git-merge の「レビュー」の節のとおり回してください";

/// 行の先頭の空白と箇条の印を除いた本体
fn line_body(line: &str) -> &str {
    let t = line.trim();
    t.strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .unwrap_or(t)
        .trim_start()
}

/// 指摘ごとの行か
fn is_finding_line(line: &str) -> bool {
    let has_text = |rest: &str| !rest.trim().is_empty();
    if let Some(rest) = line.strip_prefix("再現なし → #") {
        return rest.starts_with(|c: char| c.is_ascii_digit());
    }
    ["再現:", "再現なし:", "前提が誤り:", "抜け道:"]
        .iter()
        .any(|p| line.strip_prefix(p).is_some_and(has_text))
        || line.starts_with("指摘なし")
}

fn is_hash(s: &str) -> bool {
    (7..=64).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// 本文の `Reviewed:` の hash。形を満たさなければ deny の理由
fn reviewed_hash(body: &str) -> Result<String, String> {
    let lines: Vec<&str> = body.lines().map(line_body).collect();
    let reviewed: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("Reviewed:"))
        .map(str::trim)
        .collect();
    let mut missing = Vec::new();
    let hash = match reviewed.as_slice() {
        [h] if is_hash(h) => Some(h.to_string()),
        [h] => {
            missing.push(format!(
                "Reviewed: の値 `{h}` がコミットの hash（7〜64 桁の小文字の 16 進）ではありません"
            ));
            None
        }
        [] => {
            missing.push("Reviewed: の行がありません".to_string());
            None
        }
        _ => {
            missing.push(format!(
                "Reviewed: の行が {} つあります（最後のラウンドの HEAD を 1 つだけ書きます）",
                reviewed.len()
            ));
            None
        }
    };
    if !lines.iter().any(|l| is_finding_line(l)) {
        missing.push(
            "指摘ごとの行（再現: / 再現なし: / 再現なし → # / 前提が誤り: / 抜け道:）も 指摘なし の行もありません"
                .to_string(),
        );
    }
    match hash {
        Some(h) if missing.is_empty() => Ok(h),
        _ => Err(format!(
            "git merge の本文にレビューの記録が足りません:\n{}\n{FORM}",
            missing
                .iter()
                .map(|m| format!("  - {m}"))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_lower_hex(c: char) -> bool {
    c.is_ascii_digit() || ('a'..='f').contains(&c)
}

/// 16 進の語（コミットの hash）を印に置き換えた行と、置き換えた語。語は、前後が英数字と `_` でなく、
/// 7〜64 桁の小文字の 16 進。数字だけの語も候補にする（rebase で書き換わった hash の先頭は約 1.5% が数字だけ）。数の
/// 変更は、is_rebase_remap がコミットに解けない語として付け替えに数えない
fn mask_hashes(line: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if is_lower_hex(chars[i]) && (i == 0 || !is_word(chars[i - 1])) {
            let mut j = i;
            while j < chars.len() && is_lower_hex(chars[j]) {
                j += 1;
            }
            let run = &chars[i..j];
            let whole = j == chars.len() || !is_word(chars[j]);
            if whole && (7..=64).contains(&run.len()) {
                out.push('\0');
                words.push(run.iter().collect());
            } else {
                out.extend(run);
            }
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, words)
}

/// hunk の消した行と追加した行が同じ数で、対の行が 16 進の語を除いて同じなら、変わった語の対（消した側、追加した側）
fn paired_hash_change(minus: &[&str], plus: &[&str]) -> Option<Vec<(String, String)>> {
    if minus.is_empty() || minus.len() != plus.len() {
        return None;
    }
    let mut changed = Vec::new();
    for (m, p) in minus.iter().zip(plus) {
        let ((m_text, m_words), (p_text, p_words)) = (mask_hashes(m), mask_hashes(p));
        if m_text != p_text {
            return None;
        }
        changed.extend(m_words.into_iter().zip(p_words).filter(|(a, b)| a != b));
    }
    Some(changed)
}

/// `git diff -U0` の出力（1 ファイル分）が、hunk の対の行で 16 進の語だけを変えたものなら、変わった語の対。
/// hunk の無い変更（モードだけ、バイナリ）は None
fn replaced_hashes(diff: &str) -> Option<Vec<(String, String)>> {
    let (mut minus, mut plus) = (Vec::new(), Vec::new());
    let mut words = Vec::new();
    let mut hunks = 0;
    for line in diff.lines() {
        if line.starts_with("@@") {
            if hunks > 0 {
                words.extend(paired_hash_change(&minus, &plus)?);
            }
            minus.clear();
            plus.clear();
            hunks += 1;
        } else if hunks == 0 || line.starts_with('\\') {
            // 最初の hunk の前はファイルの見出し（`--- a/x` も含む）。`\ No newline at end of file` は行でない
        } else if let Some(r) = line.strip_prefix('-') {
            minus.push(r);
        } else {
            plus.push(line.strip_prefix('+')?);
        }
    }
    if hunks == 0 {
        return None;
    }
    words.extend(paired_hash_change(&minus, &plus)?);
    Some(words)
}

/// レビューの後に変えても挙動を変えない文書か。スキルと hook の文書（`.claude` の下、ハーネスの配布元であるリポジトリの
/// 先頭の `claude` の下、`CLAUDE.md`、`SKILL.md`）と
/// ADR（マージの前の accepted への変更もレビューを受ける）は挙動に数える
pub(super) fn is_plain_document(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.ends_with(".md")
        && !path.split('/').any(|c| c == ".claude")
        && !path.starts_with("claude/")
        && name != "CLAUDE.md"
        && name != "SKILL.md"
        && !path.starts_with("docs/adr/")
}

/// rebase の後に書き直す DVC の記録か（計算の入力の dvc.yaml は含めない）
pub(super) fn is_dvc_record(path: &str) -> bool {
    path.rsplit('/').next() == Some("dvc.lock") || path.ends_with(".dvc")
}

/// 16 進の語の対が rebase の付け替えか。`commit-refs remap` は、rebase で書き換わって消えたコミット（先端の祖先でない）の
/// hash を、それに当たるブランチのコミット（先端の祖先で、既定ブランチの祖先でない）の hash にする。依存の rev、既定ブランチの
/// コミットや別のブランチのコミットへの差し替えは挙動を変えうるので含めない
fn is_rebase_remap(dir: &Path, default: &str, tip: &str, old: &str, new: &str) -> bool {
    // 数の変更のようにコミットに解けない語が大半なので、新しい側が解けなければ古い側は調べず早く捨てる
    let Some(c) = resolve_word(dir, new) else {
        return false;
    };
    if !is_ancestor(dir, &c, tip) || is_ancestor(dir, &c, default) {
        return false;
    }
    resolve_word(dir, old).is_none_or(|c| !is_ancestor(dir, &c, tip))
}

/// from から to（ブランチの先端）までに変わったファイルのうち、挙動を変えうるもの。git diff が失敗したら None
fn behavior_changes(dir: &Path, default: &str, from: &str, to: &str) -> Option<Vec<String>> {
    // 同じ hash の対は記録の中で何度も現れるので、git を起こす判定は対ごとに 1 回にする
    let mut judged: std::collections::HashMap<(String, String), bool> = Default::default();
    let names = git::git(
        dir,
        &[
            "diff",
            "--name-only",
            "-z",
            // 改名は消したファイルと追加したファイルの両方で判定する（コードの改名を文書の名前で通さない）
            "--no-renames",
            "--no-relative",
            from,
            to,
        ],
    )?;
    let paths: Vec<&str> = names.split('\0').filter(|p| !p.is_empty()).collect();
    if paths
        .iter()
        .all(|p| is_plain_document(p) || is_dvc_record(p))
    {
        return Some(Vec::new());
    }
    // 差分は 1 回の git diff で取り、`diff --git` の行で分ける（`--name-only` と同じ並びで、改名を分けているので
    // 1 ファイルが 1 区画。内容の行は先頭が + - 空白なので、見出しの行と取り違えない）
    let all = git::git(
        dir,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            from,
            to,
        ],
    )?;
    let sections = split_diff_sections(&all);
    if sections.len() != paths.len() {
        return None;
    }
    let mut out = Vec::new();
    for (path, diff) in paths.into_iter().zip(sections) {
        if is_plain_document(path) || is_dvc_record(path) {
            continue;
        }
        let remap = replaced_hashes(diff).is_some_and(|pairs| {
            pairs.into_iter().all(|pair| {
                *judged
                    .entry(pair)
                    .or_insert_with_key(|(old, new)| is_rebase_remap(dir, default, to, old, new))
            })
        });
        if !remap {
            out.push(path.to_string());
        }
    }
    Some(out)
}

/// `git diff` の出力をファイルごとの区画（`diff --git` の行から次の行の前まで）に分ける
fn split_diff_sections(diff: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut pos = 0;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(pos);
        }
        pos += line.len();
    }
    starts.push(diff.len());
    starts.windows(2).map(|w| &diff[w[0]..w[1]]).collect()
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git::git(dir, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// 16 進の語をコミットに解く。10 進の数字だけの語は、同名の ref（`1234567` というブランチ）や、複数の object に
/// 当たる短縮 ID として解けてしまい、数の変更を付け替えに見せるので、ref 名としては解かず、object の ID として
/// 一意に当たり、それがコミットのときだけ解く（`--disambiguate` は ref を見ない）
fn resolve_word(dir: &Path, word: &str) -> Option<String> {
    if !word.bytes().all(|b| b.is_ascii_digit()) {
        return resolve_commit(dir, word);
    }
    let ids = git::git(dir, &["rev-parse", &format!("--disambiguate={word}")])?;
    let mut ids = ids.lines();
    let id = ids.next()?;
    if ids.next().is_some() {
        return None;
    }
    resolve_commit(dir, id)
}

fn resolve_commit(dir: &Path, spec: &str) -> Option<String> {
    git::git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{spec}^{{commit}}"),
        ],
    )
}

/// 本文が決まらないときの deny の理由
fn undecided_reason(why: Option<Undecided>) -> String {
    let what = match why {
        None => "本文が -m / -F で渡されていない".to_string(),
        Some(Undecided::Expanded(opt)) => format!("{opt} の値をシェルが展開する"),
        Some(Undecided::Unreadable(p)) => format!(
            "-F {p} を読めない。同じコマンドの前段でファイルを書いても、hook はその前に本文を読むので、ファイルを書く呼び出しと git merge の呼び出しを分けてください"
        ),
    };
    format!(
        "git merge の本文を読めないので、レビューの記録を確かめられません（{what}）。本文を書いたまま -m '…'、\
         クォートした区切りのヒアドキュメント（-m \"$(cat <<'EOF' … EOF)\"）か、読めるファイルの -F で渡してください。\n{FORM}"
    )
}

/// 1 本のブランチのマージを確かめる。(止める理由, 止めずに伝える文)
fn check_branch(
    dir: &Path,
    default: &str,
    branch: &str,
    full: &str,
    body: &str,
) -> (Option<String>, Option<String>) {
    let hash = match reviewed_hash(body) {
        Ok(h) => h,
        Err(r) => return (Some(r), None),
    };
    let Some(reviewed) = resolve_commit(dir, &hash) else {
        return (
            Some(format!(
                "Reviewed: の {hash} がコミットに解けません（無いか、短くて曖昧）。最後にレビューのラウンドを回した HEAD の hash を書いてください"
            )),
            None,
        );
    };
    let Some(tip) = resolve_commit(dir, full) else {
        return (Some(format!("{branch} の先端を読めません")), None);
    };
    if !is_ancestor(dir, &reviewed, &tip) {
        return (
            Some(format!(
                "Reviewed: の {hash} は {branch} の先端の祖先ではありません。rebase で書き換わったなら、\
                 git range-diff <古い土台>..<旧先端> {default}..{branch} で対応するコミットを確かめ、その rebase 後の hash を書いてください。\
                 対応が取れなければ、ブランチ全体をレビューし直してください"
            )),
            None,
        );
    }
    if is_ancestor(dir, &reviewed, default) {
        return (
            Some(format!(
                "Reviewed: の {hash} は {default} にあるコミットで、{branch} のブランチのコミットではありません。最後にレビューのラウンドを回した {branch} の HEAD を書いてください"
            )),
            None,
        );
    }
    if reviewed == tip {
        return (None, None);
    }
    let Some(changed) = behavior_changes(dir, default, &reviewed, &tip) else {
        return (
            Some(format!(
                "{hash} から {branch} の先端までの変更を読めません（git diff が失敗）"
            )),
            None,
        );
    };
    if changed.is_empty() {
        return (None, None);
    }
    let shown: Vec<String> = changed
        .iter()
        .take(SHOWN_FILES)
        .map(|p| format!("  {p}"))
        .collect();
    let more = match changed.len().saturating_sub(SHOWN_FILES) {
        0 => String::new(),
        n => format!("\n  …ほか {n} 件"),
    };
    (
        None,
        Some(format!(
            "Reviewed: の {hash} より後に、{branch} が挙動を変えうるファイルを変えています（{} 件）:\n{}{more}\n\
             マージは止めません。この変更にもう 1 ラウンド回すかは、修正の大きさと危険で決めます（/git-merge の「直す指摘の基準」の「終わり」の項）。\
             回さなかったなら、その理由がマージの本文の Impact にあるかを確かめ、無ければユーザーに伝えてください。",
            changed.len(),
            shown.join("\n"),
        )),
    )
}

impl Rule for CheckMergeReview {
    fn name(&self) -> &'static str {
        "check-merge-review"
    }

    fn check(&self, input: &Input, shell: &Shell) -> Vec<Finding> {
        let mut out = Vec::new();
        for merge in default_branch_merges(input, shell) {
            let branches: Vec<(&str, String)> = merge
                .targets
                .iter()
                .filter_map(|t| merge_source(&merge.dir, t).map(|full| (t.as_str(), full)))
                .collect();
            let [(name, full)] = branches.as_slice() else {
                if branches.len() > 1 {
                    out.push(Finding::Deny(format!(
                        "{} 本のブランチを 1 回でマージしています。本文の Reviewed: をどのブランチに当てるか決まらないので、1 本ずつマージしてください",
                        branches.len()
                    )));
                }
                continue;
            };
            let body = match merge_message(&merge.args, &merge.dir, &shell.literal_vars()) {
                Ok(Some(b)) => b,
                Ok(None) => {
                    out.push(Finding::Deny(undecided_reason(None)));
                    continue;
                }
                Err(why) => {
                    out.push(Finding::Deny(undecided_reason(Some(why))));
                    continue;
                }
            };
            let branch = full.strip_prefix("refs/heads/").unwrap_or(name);
            let (deny, context) = check_branch(&merge.dir, &merge.default, branch, full, &body);
            out.extend(deny.map(Finding::Deny));
            out.extend(context.map(Finding::Context));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::scratchpad_repo::fixture::sh;
    use super::super::test_util::TempDir;
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    #[test]
    fn splits_a_diff_into_one_section_per_file() {
        let diff = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+diff --git y\ndiff --git a/b b/b\nold mode 100644\n";
        assert_eq!(
            split_diff_sections(diff),
            vec![
                "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+diff --git y\n",
                "diff --git a/b b/b\nold mode 100644\n"
            ]
        );
        assert!(split_diff_sections("").is_empty());
    }

    #[test]
    fn accepts_a_full_sha256_reviewed_hash() {
        let body = |h: &str| format!("Merge: x\n\nReviewed: {h}\n再現: 例\n");
        assert_eq!(reviewed_hash(&body(&"a1".repeat(32))), Ok("a1".repeat(32)));
        assert_eq!(reviewed_hash(&body(&"a1".repeat(20))), Ok("a1".repeat(20)));
        assert!(reviewed_hash(&body(&"a1".repeat(33))).is_err());
        assert!(reviewed_hash(&body("abc123")).is_err());
    }

    #[test]
    fn a_finding_inside_a_sentence_is_not_a_line_and_the_reason_says_so() {
        let err =
            reviewed_hash("Merge: x\n\nReviewed: abc1234\n直した（再現: test_a）\n").unwrap_err();
        assert!(err.contains("指摘ごとの行"), "{err}");
        assert!(err.contains("文の中に括弧で入れた"), "{err}");
    }

    /// コミットの日時。hash は日時にも依存するので、固定してテストの hash を実行の時刻に依らず決める
    const FIXED_DATE: &str = "1700000000 +0000";

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_DATE", FIXED_DATE)
            .env("GIT_COMMITTER_DATE", FIXED_DATE)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(dir: &Path, args: &[&str]) {
        git_out(dir, args);
    }

    /// main に 1 コミット、feat/x に main から 1 コミット（src/a.rs）を持つリポジトリ。今のブランチは main。
    /// git の hook（手元のグローバルの core.hooksPath）は実行しない
    struct Repo {
        root: TempDir,
    }

    impl Repo {
        fn new(tag: &str) -> Repo {
            let root = TempDir::new(tag);
            let repo = Repo { root };
            let dir = repo.dir();
            std::fs::create_dir_all(&dir).unwrap();
            git(&dir, &["init", "-q", "-b", "main"]);
            for (k, v) in [
                ("user.name", "t"),
                ("user.email", "t@example.com"),
                ("core.hooksPath", "/nonexistent/hooks"),
                ("commit.gpgsign", "false"),
            ] {
                git(&dir, &["config", k, v]);
            }
            repo.write("README.md", "readme\n");
            repo.commit("init");
            git(&dir, &["switch", "-q", "-c", "feat/x"]);
            repo.write("src/a.rs", "fn a() {}\n");
            repo.commit("feat: a");
            git(&dir, &["switch", "-q", "main"]);
            repo
        }

        fn dir(&self) -> PathBuf {
            self.root.0.join("repo")
        }

        fn write(&self, path: &str, text: &str) {
            let p = self.dir().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }

        /// コミットの hash。日時を固定してあるので hash はメッセージと内容だけで決まる
        fn commit(&self, msg: &str) -> String {
            git(&self.dir(), &["add", "-A"]);
            git(&self.dir(), &["commit", "-q", "-m", msg]);
            git_out(&self.dir(), &["rev-parse", "HEAD"])
        }

        /// 直前のコミットのメッセージを変えて、hash の先頭 9 字が数字だけになるまで繰り返す（約 1.5% なので数十〜数百回）。
        /// コミットの hash
        fn amend_to_digit_only_hash(&self) -> String {
            for n in 0..5000 {
                git(
                    &self.dir(),
                    &["commit", "-q", "--amend", "-m", &format!("try {n}")],
                );
                let head = git_out(&self.dir(), &["rev-parse", "HEAD"]);
                if head[..9].bytes().all(|b| b.is_ascii_digit()) {
                    return head;
                }
            }
            panic!("先頭 9 字が数字だけの hash が見つからない");
        }

        /// feat/x に移ってファイルを書き、コミットして main に戻る。コミットの hash
        fn commit_on_branch(&self, files: &[(&str, &str)]) -> String {
            git(&self.dir(), &["switch", "-q", "feat/x"]);
            for (p, t) in files {
                self.write(p, t);
            }
            let h = self.commit("change");
            git(&self.dir(), &["switch", "-q", "main"]);
            h
        }

        /// どのブランチにも無いコミット（rebase で書き換わる前のコミットの代わり）
        fn gone_commit(&self) -> String {
            git(&self.dir(), &["switch", "-q", "-c", "gone", "main"]);
            self.write("src/gone.rs", "g\n");
            let h = self.commit("gone");
            git(&self.dir(), &["switch", "-q", "main"]);
            git(&self.dir(), &["branch", "-q", "-D", "gone"]);
            h
        }

        fn tip(&self) -> String {
            git_out(&self.dir(), &["rev-parse", "feat/x"])
        }

        /// 本文を -F のファイル（リポジトリの外）で渡して判定する
        fn check_body(&self, body: &str) -> Vec<Finding> {
            let msg = self.root.0.join("msg.txt");
            std::fs::write(&msg, body).unwrap();
            self.check(&format!("git merge --no-ff feat/x -F {}", sh(&msg)))
        }

        fn check(&self, command: &str) -> Vec<Finding> {
            let json = serde_json::json!({
                "tool_name": "Bash",
                "tool_input": {"command": command},
                "cwd": self.dir(),
            });
            let input = Input::parse(&json.to_string()).unwrap();
            CheckMergeReview.check(&input, &Shell::parse(command))
        }
    }

    fn body(reviewed: &str, findings: &str) -> String {
        format!(
            "Merge: x\n\n## Why\nw\n\n## Impact\n{findings}\n\nReviewed: {reviewed}\nBranch: feat/x\n"
        )
    }

    const FINDINGS: &str = "- 再現: `a_test` — 境界の誤り\n- 再現なし: 効率";

    fn denies(findings: &[Finding]) -> Vec<String> {
        findings
            .iter()
            .filter_map(|f| match f {
                Finding::Deny(r) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    /// 止めずに伝えた文。止めていれば panic
    fn only_context(findings: &[Finding]) -> String {
        assert!(
            denies(findings).is_empty(),
            "止めないはず: {:?}",
            denies(findings)
        );
        let contexts: Vec<String> = findings
            .iter()
            .filter_map(|f| match f {
                Finding::Context(c) => Some(c.clone()),
                _ => None,
            })
            .collect();
        match contexts.as_slice() {
            [c] => c.clone(),
            other => panic!("伝える文が 1 件のはず: {other:?}"),
        }
    }

    fn only_deny(findings: &[Finding]) -> String {
        match denies(findings).as_slice() {
            [r] => r.clone(),
            other => panic!("deny が 1 件のはず: {other:?}"),
        }
    }

    #[test]
    fn passes_when_the_reviewed_head_is_the_tip() {
        let repo = Repo::new("tip");
        let tip = repo.tip();
        assert!(repo.check_body(&body(&tip, FINDINGS)).is_empty());
        // 短い hash も解く
        assert!(repo.check_body(&body(&tip[..9], FINDINGS)).is_empty());
    }

    #[test]
    fn passes_a_double_quoted_multiline_body() {
        let repo = Repo::new("double");
        let tip = repo.tip();
        let body = body(&tip, "- 再現: a_test — 境界の誤り\n- 再現なし → #12: 効率");
        let r = repo.check(&format!("git merge --no-ff feat/x -m \"{body}\""));
        assert!(denies(&r).is_empty(), "{:?}", denies(&r));
    }

    #[test]
    fn passes_documents_dvc_records_and_remap_after_the_reviewed_head() {
        let repo = Repo::new("after-ok");
        let gone = repo.gone_commit();
        let reviewed = repo.commit_on_branch(&[("src/b.rs", &format!("// see {}\n", &gone[..9]))]);
        // remap は、rebase で書き換わって消えたコミットの hash をブランチのコミットの hash に付け替える
        let remapped = format!("// see {}\n", &reviewed[..9]);
        repo.commit_on_branch(&[
            ("docs/notes.md", "notes\n"),
            ("docs/issues/0001-x.md", "issue\n"),
            ("examples/a/dvc.lock", "outs: 1\n"),
            ("examples/a/out.dvc", "md5: 1\n"),
            ("src/b.rs", &remapped),
        ]);
        let r = repo.check_body(&body(&reviewed, FINDINGS));
        assert!(
            r.is_empty(),
            "伝えることも無いはず: {:?}",
            r.iter()
                .map(|f| match f {
                    Finding::Deny(s) | Finding::Context(s) => s.clone(),
                    Finding::Prepend { context, .. } => context.clone(),
                })
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn tells_code_and_test_changes_after_the_reviewed_head_without_denying() {
        let repo = Repo::new("after-code");
        let reviewed = repo.tip();
        repo.commit_on_branch(&[("src/a.rs", "fn a() { b() }\n"), ("docs/n.md", "n\n")]);
        let c = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(c.contains("src/a.rs"), "{c}");
        assert!(!c.contains("docs/n.md"), "{c}");
        // 回さないなら、その理由を本文に書く
        assert!(c.contains("理由"), "{c}");
        assert!(c.contains("本文"), "{c}");
    }

    #[test]
    fn tells_hex_swaps_that_do_not_point_at_branch_commits() {
        let repo = Repo::new("hex-swap");
        let reviewed = repo.commit_on_branch(&[("Cargo.toml", "rev = \"0123abcd4\"\n")]);
        // 依存の rev や期待値の 16 進の定数は、このリポジトリのブランチのコミットを指さない
        repo.commit_on_branch(&[("Cargo.toml", "rev = \"9876fedc1\"\n")]);
        let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(r.contains("Cargo.toml"), "{r}");
    }

    #[test]
    fn tells_hash_swaps_that_are_not_a_rebase_remap() {
        // remap は rebase で消えたコミット（先端の祖先でない）の hash を、ブランチのコミット（既定ブランチに無い）の hash にする
        let repo = Repo::new("swap-kinds");
        let main = git_out(&repo.dir(), &["rev-parse", "main"]);
        let gone = repo.gone_commit();
        let line = |h: &str| format!("base = \"{}\"\n", &h[..9]);
        // 既定ブランチのコミットへの差し替え
        let reviewed = repo.commit_on_branch(&[("src/c.rs", &line(&gone))]);
        repo.commit_on_branch(&[("src/c.rs", &line(&main))]);
        let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(r.contains("src/c.rs"), "{r}");
        // ブランチのコミットどうしの差し替え（消した側が先端の祖先）
        let first = repo.tip();
        let reviewed = repo.commit_on_branch(&[("src/d.rs", &line(&first))]);
        repo.commit_on_branch(&[("src/d.rs", &line(&reviewed))]);
        let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(r.contains("src/d.rs"), "{r}");
    }

    #[test]
    fn counts_skill_hook_documents_and_adrs_as_behavior() {
        for path in [
            ".claude/skills/a/SKILL.md",
            ".claude/README.md",
            "claude/skills/a/references/r.md",
            "claude/README.md",
            "CLAUDE.md",
            "sub/CLAUDE.md",
            "skills/b/SKILL.md",
            "docs/adr/0001-x.md",
            "examples/a/dvc.yaml",
        ] {
            let repo = Repo::new("after-docs");
            let reviewed = repo.tip();
            repo.commit_on_branch(&[(path, "text\n")]);
            let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
            assert!(r.contains(path), "{path}: {r}");
        }
    }

    #[test]
    fn denies_a_body_without_one_reviewed_line() {
        let repo = Repo::new("form");
        let tip = repo.tip();
        let none = only_deny(&repo.check_body(&format!("Merge: x\n\n{FINDINGS}\n")));
        assert!(none.contains("Reviewed: <"), "{none}");
        let two =
            only_deny(&repo.check_body(&format!("{}Reviewed: {tip}\n", body(&tip, FINDINGS))));
        assert!(two.contains("Reviewed:"), "{two}");
        for bad in ["", "abc", "HEAD", "ABCDEF1234", "feat/x"] {
            let r = only_deny(&repo.check_body(&body(bad, FINDINGS)));
            assert!(r.contains("Reviewed:"), "{bad}: {r}");
        }
    }

    #[test]
    fn denies_a_body_without_finding_lines() {
        let repo = Repo::new("findings");
        let tip = repo.tip();
        for findings in [
            "",
            "レビューは 3 ラウンド（再現: `a_test`）",
            "- 再現:",
            "- 再現なし → 効率",
            "- 再現なし:",
            "- 再現なし: ",
            "- 前提が誤り:",
        ] {
            let r = only_deny(&repo.check_body(&body(&tip, findings)));
            assert!(r.contains("再現なし: <指摘の要旨>"), "{findings}: {r}");
            assert!(r.contains("指摘なし"), "{findings}: {r}");
        }
    }

    #[test]
    fn accepts_each_finding_form() {
        let repo = Repo::new("forms");
        let tip = repo.tip();
        for findings in [
            "再現: `a_test`",
            "- 再現なし → #0190: 効率",
            "- 再現なし: 効率（呼び出しごとに読み直す）",
            "* 前提が誤り: 関数は既に検査している",
            "  - 抜け道: 作為的な書き方",
            "指摘なし",
            "- 指摘なし（high で 1 ラウンド）",
        ] {
            let r = repo.check_body(&body(&tip, findings));
            assert!(denies(&r).is_empty(), "{findings}: {:?}", denies(&r));
        }
    }

    #[test]
    fn denies_a_reviewed_hash_off_the_branch() {
        let repo = Repo::new("off");
        // rebase で書き換わったときと同じく、ブランチの先端の祖先でないコミット
        git(&repo.dir(), &["switch", "-q", "-c", "other"]);
        repo.write("src/c.rs", "c\n");
        let other = repo.commit("other");
        git(&repo.dir(), &["switch", "-q", "main"]);
        let r = only_deny(&repo.check_body(&body(&other, FINDINGS)));
        assert!(r.contains("range-diff"), "{r}");
        // 既定ブランチのコミット
        let main = git_out(&repo.dir(), &["rev-parse", "main"]);
        let r = only_deny(&repo.check_body(&body(&main, FINDINGS)));
        assert!(r.contains("ブランチのコミット"), "{r}");
        // コミットに解けない
        let r = only_deny(&repo.check_body(&body("0000000deadbeef", FINDINGS)));
        assert!(r.contains("0000000deadbeef"), "{r}");
    }

    #[test]
    fn denies_a_merge_whose_body_is_not_known() {
        let repo = Repo::new("nobody");
        for cmd in [
            "git merge --no-ff feat/x",
            "git merge --no-ff feat/x -m \"$MSG\"",
            "git merge --no-ff feat/x -F /nonexistent/msg.txt",
        ] {
            let r = only_deny(&repo.check(cmd));
            assert!(r.contains("本文"), "{cmd}: {r}");
        }
        // 同じコマンドの前段で書くファイルは、hook の時点ではまだ無いか古い
        let r = only_deny(&repo.check(
            "cat > /nonexistent/msg.txt <<'EOF'\nx\nEOF\ngit merge --no-ff feat/x -F /nonexistent/msg.txt",
        ));
        assert!(r.contains("呼び出しを分けて"), "{r}");
    }

    #[test]
    fn reads_a_heredoc_body() {
        let repo = Repo::new("heredoc");
        let tip = repo.tip();
        let cmd = format!(
            "git merge --no-ff feat/x -m \"$(cat <<'EOF'\n{}EOF\n)\"",
            body(&tip, FINDINGS)
        );
        assert!(denies(&repo.check(&cmd)).is_empty());
    }

    #[test]
    fn denies_an_octopus_merge() {
        let repo = Repo::new("octopus");
        git(&repo.dir(), &["branch", "feat/y", "feat/x"]);
        let tip = repo.tip();
        let msg = repo.root.0.join("msg.txt");
        std::fs::write(&msg, body(&tip, FINDINGS)).unwrap();
        let r = only_deny(&repo.check(&format!("git merge --no-ff feat/x feat/y -F {}", sh(&msg))));
        assert!(r.contains("1 本ずつ"), "{r}");
    }

    #[test]
    fn does_not_check_the_previous_branch_of_the_hook_time_after_a_switch() {
        let repo = Repo::new("dash-after-switch");
        // feat/old から feat/x に移った worktree。hook の時点の @{-1} は feat/old
        git(&repo.dir(), &["switch", "-q", "-c", "feat/old", "main"]);
        repo.write("src/old.rs", "o\n");
        repo.commit("feat: old");
        git(&repo.dir(), &["switch", "-q", "feat/x"]);
        let msg = repo.root.0.join("msg.txt");
        std::fs::write(&msg, body(&repo.tip(), FINDINGS)).unwrap();
        // git は switch の後の直前のブランチ（feat/x）をマージする。feat/old の Reviewed: と照合しない
        // （このマージは guard-git-merge が止める）
        for target in ["-", "@{-1}"] {
            let cmd = format!(
                "git switch main && git merge --no-ff {target} -F {}",
                sh(&msg)
            );
            assert!(denies(&repo.check(&cmd)).is_empty(), "{cmd}");
        }
    }

    #[test]
    fn ignores_merges_outside_the_default_branch_and_merge_control() {
        let repo = Repo::new("ignore");
        for cmd in [
            "git merge --abort",
            "git merge --continue",
            "git switch feat/x && git merge main",
        ] {
            assert!(denies(&repo.check(cmd)).is_empty(), "{cmd}");
        }
    }

    #[test]
    fn masks_whole_hex_words_of_7_to_64_digits() {
        let masked = |l: &str| mask_hashes(l).0;
        assert_eq!(masked("see b7e01d512。"), masked("see 0123abcd4。"));
        assert_eq!(
            mask_hashes("see b7e01d512。").1,
            vec!["b7e01d512".to_string()]
        );
        // 数字だけの語も候補にする（付け替えかは is_rebase_remap が git で確かめる）
        assert_eq!(
            mask_hashes("see 123456789。").1,
            vec!["123456789".to_string()]
        );
        assert_eq!(masked("k = 1234567"), masked("k = 1234568"));
        // 7 桁に満たない数は候補にしない
        assert_ne!(masked("k = 42"), masked("k = 43"));
        // 語の一部は置き換えない
        assert_ne!(masked("xabcdef12"), masked("xabcdef13"));
        assert_ne!(masked("abc12"), masked("abc13"));
        assert_ne!(masked("x1234567"), masked("x1234568"));
    }

    #[test]
    fn passes_a_remap_of_a_digit_only_hash() {
        let repo = Repo::new("digit-remap");
        let gone = repo.gone_commit();
        git(&repo.dir(), &["switch", "-q", "feat/x"]);
        repo.write("src/b.rs", &format!("// see {}\n", &gone[..9]));
        repo.commit("change");
        let reviewed = repo.amend_to_digit_only_hash();
        git(&repo.dir(), &["switch", "-q", "main"]);
        repo.commit_on_branch(&[("src/b.rs", &format!("// see {}\n", &reviewed[..9]))]);
        let r = repo.check_body(&body(&reviewed, FINDINGS));
        assert!(r.is_empty(), "付け替えは通知しない");
    }

    #[test]
    fn tells_a_number_change_that_collides_with_a_ref_name() {
        let repo = Repo::new("number-ref");
        let reviewed = repo.commit_on_branch(&[("src/n.rs", "const K: u64 = 1234566;\n")]);
        // 同名の ref（ブランチのコミットを指す）があっても、数は付け替えの hash とみなさない
        git(&repo.dir(), &["branch", "-q", "1234567", "feat/x"]);
        repo.commit_on_branch(&[("src/n.rs", "const K: u64 = 1234567;\n")]);
        let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(r.contains("src/n.rs"), "{r}");
    }

    #[test]
    fn tells_a_number_change_that_is_not_a_commit() {
        let repo = Repo::new("number-change");
        let reviewed = repo.commit_on_branch(&[("src/n.rs", "const K: u64 = 1234567;\n")]);
        repo.commit_on_branch(&[("src/n.rs", "const K: u64 = 1234568;\n")]);
        let r = only_context(&repo.check_body(&body(&reviewed, FINDINGS)));
        assert!(r.contains("src/n.rs"), "{r}");
    }

    #[test]
    fn replaced_hashes_needs_paired_hunks() {
        let remap = "diff --git a/r.md b/r.md\n--- a/r.md\n+++ b/r.md\n@@ -3 +3 @@\n-at b7e01d512 and fe00aa111\n+at 0123abcd4 and fe00aa111\n";
        assert_eq!(
            replaced_hashes(remap),
            Some(vec![("b7e01d512".to_string(), "0123abcd4".to_string())])
        );
        // 複数の hunk の対を集める
        let two =
            "@@ -1 +1 @@\n-a b7e01d512\n+a 0123abcd4\n@@ -5 +5 @@\n-b fe00aa111\n+b fe00aa222\n";
        assert_eq!(replaced_hashes(two).map(|p| p.len()), Some(2));
        let text = "--- a/r.md\n+++ b/r.md\n@@ -3 +3 @@\n-at b7e01d512\n+on 0123abcd4\n";
        assert_eq!(replaced_hashes(text), None);
        let added = "--- a/r.md\n+++ b/r.md\n@@ -3,0 +4 @@\n+at 0123abcd4\n";
        assert_eq!(replaced_hashes(added), None);
        // hunk の無い変更（モードだけ、バイナリ）
        assert_eq!(
            replaced_hashes("diff --git a/x b/x\nold mode 100644\nnew mode 100755\n"),
            None
        );
        assert_eq!(replaced_hashes(""), None);
    }
}
