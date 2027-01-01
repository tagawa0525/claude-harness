//! pre-merge-check: gh pr merge 実行前にマージの前提条件を検証する
//!
//! CLAUDE.md の必須ゲートをツールレベルで強制する:
//! 1. マージ方式は --merge のみ（--squash / --rebase は禁止）
//! 3. マージコミット本文に ## Why / ## What / ## Impact が揃っている
//! 4. CI チェックが未完了・失敗していない
//! 5. reviewDecision が CHANGES_REQUESTED / REVIEW_REQUIRED でない
//! 6. 未解決のレビュースレッドがない
//! 7. head が base（origin/main）より遅れていない（リベースしてからマージコミットする）
//! 8. PR がレビュー（失敗していない bot のレビューか、書き込める人のローカルレビューの記録 record-local-review.sh）を
//!    1 度は受けている。止めるのは 1 度も受けていない PR だけで、安く確かめられ判断が要らない。直した後の head に
//!    もう 1 ラウンド行うかは、修正の大きさと危険からモデルが決める（ADR-0066）ので、head がレビューに覆われていなければ
//!    止めずに、最も近いレビュー済みの head から変わった PR のファイルを additionalContext で伝える。
//!    覆われているとみなして伝えないのは、失敗していない最後の bot のレビューが head を見ている、リベースだけで hash が変わった head
//!    （base からの PR の差分がレビュー済みと同じ。ADR-0021）、文書（変更ファイルがすべて docs/ 配下。ADR-0004）だけの
//!    PR で自動レビューに 1 度成功している、head の記録か、最後の記録（High なし）の SHA から rebase だけした head
//!    （ADR-0043、ADR-0059。判定は decide-next.sh と同じ）のとき。
//!    レビューが失敗した（トークン枯渇・内部エラー）PR は、コードの問題ではないので 4 の CI 失敗としては数えず、
//!    ほかにレビューが無ければここでレビュー未実施として報告する。1 ラウンド目はローカルレビューの記録でいつでも済ませられる
//!    ので、解除するエスケープは置かない。bot のレビューが 1 件も無くチェックも失敗していないリポジトリ（自動レビューが
//!    未設定）は検査しない。Copilot のレビューが来ていれば、その指摘への対応は 6（未解決スレッド）が見る。
//! 9. PR が新しい ADR を 2 件以上加えていない（1 ブランチ 1 トピック。判定はローカルの
//!    git merge の pre-git-merge-check と共有）。1 つの決定を複数の ADR に分けたときと、
//!    決定前の案（status: proposed）の ADR をまとめて加えるときだけ ALLOW_MULTI_TOPIC=<理由> で解除する
//! 10. マージで head のブランチが消えるとき（--delete-branch か、リポジトリの delete_branch_on_merge。設定を読めなければ
//!     消えるとみなす）、PR の head のブランチを base にした、同じリポジトリの開いている PR（積み重ねた PR）が無い。GitHub は
//!     消えたブランチを base にした開いている PR を閉じる（閉じた PR は base を付け替えられない）ので、上の PR ごとに
//!     `gh pr edit <番号> --base <base>` を示して止める。fork からの PR は、消えるのが fork の側のブランチなので検査しない
//!
//! 1 と 3 はコマンド文字列だけで判定する。4〜10 は gh で GitHub に問い合わせ、
//! 問い合わせに失敗したら deny する（確認できない状態でマージさせない）。
//! gh の引数列は bash の実装と同一に保つ（テストの偽 gh が引数の前方一致で応答する）

use super::check_merge_review::{is_dvc_record, is_plain_document};
use super::pre_git_merge_check::multi_topic_reason;
use super::pre_pr_create_check::{body_text, missing_headings, unreadable_body_file};
use super::{Rule, apply_escape_to_reasons, earlier_step_names};
use crate::gh;
use crate::git::git;
use crate::input::Input;
use crate::output::Finding;
use crate::script::pr_url;
use crate::shell::{Arg, Cmd, Escape, Piece, Shell, asks_help, has_flag, help_hint, opt_value};
use design_records::is_adr_path;
use serde_json::Value;

pub struct PreMergeCheck;

/// 同じコマンドで gh pr merge より前に走るはずだったコマンドを挙げ、分けて投げ直す方法を示す。
/// 4〜10 は実行する前の GitHub とブランチの状態で判定するので、前のコマンド（ローカルレビューの記録、push）が
/// 変える状態は反映されず、拒むとそれらも実行されない。git と gh はサブコマンドまで挙げる（`gh issue` と
/// `gh pr` を区別する）
fn earlier_commands_hint(shell: &Shell, merge: &Cmd) -> String {
    let names = earlier_step_names(shell, merge);
    if names.is_empty() {
        return String::new();
    }
    format!(
        "\n同じコマンドで gh pr merge より前にあるコマンド（{}）は、この判定の後に走るので判定に反映されず、\
         拒んだのでどれも実行されていません。それらで状態を変える（ローカルレビューの記録、push など）なら、\
         先に別の呼び出しで実行してから、gh pr merge を前に cd だけを付けた呼び出しで投げ直してください",
        // cd を取り除かせない: サブエージェントのスレッドは呼び出しごとに cwd が戻り、cd の無い gh は、番号やブランチ名の指定を別の
        // リポジトリの PR として解く。レビューの記録を読む git も cwd のリポジトリで動く
        names.join(", ")
    )
}

/// 引数から PR の指定（番号、URL、ブランチ名）を探す。値を取るフラグの値を飛ばして、最初の位置引数を採る
/// （`gh pr merge -R owner/repo 12 …` と、本文の後ろに指定を置く形にも対応）。指定の形はここで解かず、そのまま
/// `gh pr view` に渡す（gh pr merge と同じ解き方で同じ PR を検査する。形ごとに手で解くと、解けない形のときに cwd の
/// ブランチの PR を検査したまま、gh は指定の PR をマージする）
fn pr_selector(args: &[Arg]) -> Option<&Arg> {
    // gh pr merge の、値を次の語で取るフラグ（`--flag=値` の形は 1 語なので、下の `-` で始まる語として飛ばす）
    const VALUE_FLAGS: &[&str] = &[
        "-R",
        "--repo",
        "-F",
        "--body-file",
        "-b",
        "--body",
        "-t",
        "--subject",
        "-A",
        "--author-email",
        "--match-head-commit",
    ];
    let mut skip = false;
    for a in args {
        let t = a.text.as_str();
        if skip {
            skip = false;
        } else if VALUE_FLAGS.contains(&t) {
            skip = true;
        } else if !t.starts_with('-') && !t.is_empty() {
            return Some(a);
        }
    }
    None
}

/// SHA を短縮して読みやすくする（7 文字未満はそのまま）
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// jq `@uri` と同じ集合（A-Za-z0-9 -_.~）以外をパーセントエンコードする
fn uri_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// gh の `--jq` 出力（JSON 値の並び）を配列として読む
fn json_stream(s: &str) -> Option<Vec<Value>> {
    serde_json::Deserializer::from_str(s)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .ok()
}

/// 文書の配置先。ここだけを変える PR は最初の自動レビューで足りる（検証 8、ADR-0004）
const DOCS_DIR: &str = "docs/";

/// PR の変更ファイル（移動は旧パスも）。取得できなければ None
fn pr_files(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    number: &str,
) -> Option<Vec<String>> {
    gh::gh_on(
        dir,
        host,
        &[
            "api",
            "--paginate",
            &format!("repos/{owner}/{name}/pulls/{number}/files"),
            "--jq",
            // 移動は旧パスも数える。src/ から docs/ への移動は、filename だけを見ると
            // コードを消す変更が文書だけに見える
            ".[] | .filename, (.previous_filename // empty)",
        ],
    )
    .ok()
    .map(|s| {
        s.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    })
}

/// PR の変更ファイルがすべて文書か。取得できない・1 件も無いときは文書だけとみなさない
fn is_docs_only(files: Option<&[String]>) -> bool {
    files.is_some_and(|f| !f.is_empty() && f.iter().all(|p| p.starts_with(DOCS_DIR)))
}

/// head がローカルレビューの記録（record-local-review.sh。High なし）で覆われているか。head の記録がある（ADR-0043）か、
/// 最後の記録の SHA から rebase だけした head（ADR-0059）なら true。Copilot のレビューの
/// 有無・到着・内容は見ない。High のある記録は数えない（High を直せば head が変わるので、その head には直して
/// いない High が残る）。同じ head に記録が複数あれば、最後の記録で決める（回し直して見つけた High を前の記録で
/// 隠さない）。記録は、書き込める人のコメントだけを数える（第三者が記録を偽ってレビューを回避できないように）。
/// `rebase_base` は rebase だけかを比べるときの base（base ブランチの GitHub 上の今の先頭）で、要るときだけ呼ぶ。
/// None なら比べない。記録を取得できなければ Err、比べられないときは false。decide-next.sh と request-rereview.sh も
/// `claude-hooks local-review-covers` からこれを使う（記録の読み方を 1 か所に置く）
fn local_review_covers(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    number: &str,
    head_sha: &str,
    rebase_base: impl FnOnce() -> Option<String>,
) -> Result<bool, ()> {
    let marks = local_review_marks(dir, host, owner, name, number)?;
    Ok(marks_cover(dir, &marks, head_sha, rebase_base))
}

/// 書き込める人のローカルレビューの記録の 1 行目を、古い順に改行でつないだもの。取得できなければ Err
fn local_review_marks(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    number: &str,
) -> Result<String, ()> {
    gh::gh_on(
        dir,
        host,
        &[
            "api",
            "--paginate",
            &format!("repos/{owner}/{name}/issues/{number}/comments?per_page=100"),
            "--jq",
            ".[] | select(.author_association | IN(\"OWNER\", \"MEMBER\", \"COLLABORATOR\")) | select(.body | startswith(\"<!-- local-review \")) | (.body | split(\"\\n\")[0])",
        ],
    )
}

/// ローカルレビューの記録のコメントの 1 行目（record-local-review が書く印）。読むのは [`local_review_marks`] と
/// [`marks_cover`]、[`last_local_record`]、[`local_review_rebase_source`] で、`high=0 ` の字面で High の無い記録を見分ける
pub(crate) fn local_review_mark(sha: &str, high: u64, medium: u64, low: u64) -> String {
    format!("<!-- local-review sha={sha} high={high} medium={medium} low={low} -->")
}

/// 記録（[`local_review_marks`]）が head を覆うか（[`local_review_covers`] の判定）
fn marks_cover(
    dir: &std::path::Path,
    marks: &str,
    head_sha: &str,
    rebase_base: impl FnOnce() -> Option<String>,
) -> bool {
    let prefix = format!("<!-- local-review sha={head_sha} ");
    let mut recorded = false;
    for line in marks.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            recorded = rest.starts_with("high=0 ");
        }
    }
    recorded
        || local_review_rebase_source(marks).is_some_and(|old| {
            old != head_sha && rebase_base().is_some_and(|b| same_pr_diff(dir, &b, old, head_sha))
        })
}

/// 最後の記録の SHA と、それに High があるか。SHA が head か完全な 16 進の SHA の記録だけを数え、形の崩れた記録は
/// レビューに数えない
fn last_local_record<'a>(marks: &'a str, head_sha: &str) -> Option<(&'a str, bool)> {
    marks.lines().rev().find_map(|line| {
        let (sha, rest) = line
            .strip_prefix("<!-- local-review sha=")?
            .split_once(' ')?;
        (sha == head_sha || is_hex_sha(sha)).then(|| (sha, !rest.starts_with("high=0 ")))
    })
}

/// リベースだけの判定（[`same_pr_diff`]）の比較元にするローカルレビューの記録の SHA（ADR-0059）。`marks` は記録の
/// 1 行目を古い順に並べたもの。SHA を問わず最後の記録を使い、それに High があれば比較元を返さない。High の無い
/// 記録のうち最後のものを選ばないのは、同じ差分を回し直して見つけた High を前の記録で隠さないため
fn local_review_rebase_source(marks: &str) -> Option<&str> {
    let rest = marks
        .lines()
        .last()?
        .strip_prefix("<!-- local-review sha=")?;
    let (sha, rest) = rest.split_once(' ')?;
    // 形は record-local-review（[`local_review_mark`]）が書く 16 進の小文字。崩れた記録は High ありと同じく比較元にしない
    // （git の引数に渡すので、- で始まる値も通さない）
    (is_hex_sha(sha) && rest.starts_with("high=0 ")).then_some(sha)
}

/// 完全な SHA（SHA-1 の 40 桁か SHA-256 の 64 桁の 16 進の小文字）か。短い SHA は別のコミットに解けうるので受けない
fn is_hex_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `claude-hooks local-review-covers <owner>/<repo> <PR 番号> <head の SHA>` の本体（decide-next.sh と request-rereview.sh が
/// hook と同じ判定を使うため）。host は PR のホスト。rebase だけかは hook と同じく dir の clone のコミットで比べ（無ければ
/// origin から取る）、比べられなければ false。記録を取得できなければ Err
pub fn local_review_covers_for_pr(
    dir: &std::path::Path,
    host: Option<&str>,
    repo: &str,
    number: &str,
    head_sha: &str,
) -> Result<bool, ()> {
    let (owner, name) = repo.split_once('/').ok_or(())?;
    if !is_hex_sha(head_sha) || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    local_review_covers(dir, host, owner, name, number, head_sha, || {
        let base_ref = gh::gh_on(
            dir,
            host,
            &[
                "api",
                &format!("repos/{owner}/{name}/pulls/{number}"),
                "--jq",
                ".base.ref",
            ],
        )
        .ok()?;
        base_tip(dir, host, owner, name, base_ref.trim())
    })
}

/// `-R` の値（`OWNER/REPO`、`HOST/OWNER/REPO`、`https://HOST/OWNER/REPO`）の owner と name。ホストは github.com に
/// 限らない（GitHub Enterprise の PR も検査する。ホストは [`repo_host`]）。読めない形は空の組を返して検査の対象にしない
fn split_repo(r: &str) -> (&str, &str) {
    let r = r.trim_end_matches('/');
    let r = r.strip_suffix(".git").unwrap_or(r);
    let (r, has_scheme) = match r
        .strip_prefix("https://")
        .or_else(|| r.strip_prefix("http://"))
    {
        Some(rest) => (rest, true),
        None => (r, false),
    };
    let parts: Vec<&str> = r.split('/').collect();
    let (owner, name) = match parts.as_slice() {
        [owner, name] if !has_scheme => (*owner, *name),
        [_host, owner, name] => (*owner, *name),
        _ => return ("", ""),
    };
    if owner.is_empty() || name.is_empty() {
        return ("", "");
    }
    (owner, name)
}

/// API の呼び先のホスト（gh api は cwd のリポジトリのホストでなく GH_HOST につなぐので、gh_on で渡す）。gh が解いた PR の
/// url のホスト（一覧を問わない）、`-R` のホスト、ホストの無い `-R`（OWNER/REPO）なら gh と同じく GH_HOST か github.com、
/// `-R` も無ければ cwd のリポジトリの url のホスト（cwd）の順。どれも読めなければ None（GH_HOST を触らない）
fn pr_host(
    resolved: Option<&str>,
    r: Option<&str>,
    gh_host: Option<&str>,
    cwd: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(host) = resolved {
        return Some(host.to_string());
    }
    let Some(r) = r else {
        return cwd();
    };
    Some(repo_host(r).unwrap_or_else(|| {
        gh_host
            .filter(|h| !h.is_empty())
            .map_or(crate::github::DEFAULT_HOST, crate::github::without_port)
            .to_ascii_lowercase()
    }))
}

/// `-R` の値のホスト（[`split_repo`] と同じ形を読む）。ホストを書かない形（`OWNER/REPO`）は None。ポートは除く
/// （GH_HOST に渡すので、gh がポートを除いたホスト名で記録するログインに合わせる）
fn repo_host(r: &str) -> Option<String> {
    let r = r
        .strip_prefix("https://")
        .or_else(|| r.strip_prefix("http://"))
        .unwrap_or(r);
    match r
        .trim_end_matches('/')
        .split('/')
        .collect::<Vec<_>>()
        .as_slice()
    {
        [host, _, _] if !host.is_empty() => Some(
            host.split_once(':')
                .map_or(*host, |(h, _)| h)
                .to_ascii_lowercase(),
        ),
        _ => None,
    }
}

/// PR のホストが GitHub のホストの一覧に無ければ、止める理由。pre-merge-check はそのホストに問い合わせて検査できるが、
/// 止めた後に案内する PR のスクリプト（record-local-review.sh など）は一覧に無いホストの URL を受けず、抜けられない
fn unlisted_host_reason(host: Option<&str>, hosts: &crate::github::Hosts) -> Option<String> {
    let host = host.filter(|h| !hosts.is_host(h))?;
    Some(format!(
        "PR のホスト {host} が、GitHub のホストの一覧（環境変数 {}）にありません。PR のスクリプト（request-rereview.sh、\
         record-local-review.sh など）がこのホストの URL を受けないので、{} に {host} を追加してから（シェルの環境か \
         settings.json の env。claude-harness の README の「GitHub Enterprise で使う」）、もう一度実行してください",
        crate::github::HOSTS_VAR,
        crate::github::HOSTS_VAR
    ))
}

/// ファイルの内容を `ref` 時点で読む contents API の endpoint
fn contents_endpoint(owner: &str, name: &str, path: &str, git_ref: &str) -> String {
    // 区切りの / は残し、# ? 空白などをフラグメントや query と読まれないようにする
    let path: Vec<String> = path.split('/').map(uri_encode).collect();
    format!(
        "repos/{owner}/{name}/contents/{}?ref={git_ref}",
        path.join("/")
    )
}

/// PR の base ブランチの今の先頭（GitHub の値）
fn base_tip(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    base_ref: &str,
) -> Option<String> {
    if base_ref.is_empty() {
        return None;
    }
    gh::gh_on(
        dir,
        host,
        &[
            "api",
            &format!("repos/{owner}/{name}/branches/{}", uri_encode(base_ref)),
            "--jq",
            ".commit.sha",
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

/// 失敗していない最後の bot レビューが見た commit（無ければ None）。Copilot はレビューできなかったときも、commit_id の
/// ある本文だけのレビューを提出するので、レビューの有無では判定できない（失敗の文言と、本文の 1 行目で見ることは get-latest-review.sh と同じ。bot は Copilot に限らない）。
/// 取得できなければ Err
fn last_successful_review(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    number: &str,
) -> Result<Option<String>, ()> {
    let out = gh::gh_on(
        dir,
        host,
        &[
            "api",
            "--paginate",
            &format!("repos/{owner}/{name}/pulls/{number}/reviews"),
            "--jq",
            &format!(
                "[.[] | select(.user.type == \"Bot\") | select((.body // \"\") | (split(\"\\n\")[0] // \"\") | test(\"{}\"; \"i\") | not) | .commit_id] | last // \"\"",
                crate::script::get_latest_review::FAILED_PATTERN
            ),
        ],
    )?;
    // --paginate はページごとに --jq を適用するので、最後の空でない行が最後のレビュー
    Ok(out
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(str::to_string))
}

/// リベースだけで head の hash が変わったか。レビュー済みの `old` と今の `new` で、base からの PR の差分が
/// 同一なら true（ADR-0021）。`base` は PR の base ブランチの今の先頭の SHA。base 側の変更（main に入った他の PR）は、それぞれの merge-base からの
/// 差分を取ることで含めない。確かめられないとき（コミットが無い、git が失敗）は false
fn same_pr_diff(dir: &std::path::Path, base: &str, old: &str, new: &str) -> bool {
    // force push で置き換わった旧 head は、リベースした worktree 以外には無いことがある。
    // base は GitHub が返した今の先頭。手元の origin/<base> は古いことがあり、古い base では
    // main の変更を巻き戻した head も、両側の merge-base が同じになって一致して見える。
    // 新 head も、別の clone から push して手元に無いことがある（local-review-covers は PR の worktree 以外でも走る）
    if ![old, base, new].iter().all(|sha| have_commit(dir, sha)) {
        return false;
    }
    let (Some(old_base), Some(new_base)) = (
        git(dir, &["merge-base", base, old]),
        git(dir, &["merge-base", base, new]),
    ) else {
        return false;
    };
    // 1. PR が触るファイルの内容（モードを含む）がそっくり同じ
    let paths = |b: &str, h: &str| {
        git(dir, &["diff", "--no-renames", "--name-only", "-z", b, h]).unwrap_or_default()
    };
    let (old_paths, new_paths) = (paths(&old_base, old), paths(&new_base, new));
    let files: std::collections::BTreeSet<&str> = old_paths
        .split('\0')
        .chain(new_paths.split('\0'))
        .filter(|p| !p.is_empty())
        .collect();
    if files.is_empty() {
        return false;
    }
    // base 側がそのファイルを変えていないことも要る。変えていると、旧 head が触れなかった
    // ファイルを新 head が main の変更ごと元に戻した場合も、内容が一致して見える
    // ファイル名は pathspec ではなくリテラルに渡す
    let entry = |h: &str, p: &str| git(dir, &["--literal-pathspecs", "ls-tree", h, "--", p]);
    if files.iter().all(|p| {
        let (o, n) = (entry(old, p), entry(new, p));
        o.is_some() && o == n && entry(&old_base, p) == entry(&new_base, p)
    }) {
        return true;
    }
    // 2. main も同じファイルを変えていて内容は一致しないが、PR の差分（前後の文脈を含む）が同じ
    fingerprint(dir, &old_base, old).is_some_and(|o| Some(o) == fingerprint(dir, &new_base, new))
}

/// コミットが手元にあるか。無ければ origin から取る
fn have_commit(dir: &std::path::Path, sha: &str) -> bool {
    let have = || git(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
    have() || (git(dir, &["fetch", "-q", "origin", sha]).is_some() && have())
}

/// レビュー済みの `reviewed` から `head` までに変わったファイルのうち、PR の変更ファイルで挙動を変えうるもの
/// （スキルと hook の文書と ADR を除く `.md`、`dvc.lock` と `.dvc` を除く。ローカルのマージの check-merge-review と
/// 同じ線）。PR の変更ファイルに限るのは、rebase で入った base の変更を挙げないため。確かめられなければ None
fn changed_since(
    dir: &std::path::Path,
    reviewed: &str,
    head: &str,
    files: Option<&[String]>,
) -> Option<Vec<String>> {
    let files = files?;
    if !is_hex_sha(reviewed) || !have_commit(dir, reviewed) || !have_commit(dir, head) {
        return None;
    }
    let changed = git(
        dir,
        &["diff", "--no-renames", "--name-only", "-z", reviewed, head],
    )?;
    Some(
        changed
            .split('\0')
            .filter(|p| !p.is_empty() && files.iter().any(|f| f == p))
            .filter(|p| !is_plain_document(p) && !is_dvc_record(p))
            .map(str::to_string)
            .collect(),
    )
}

/// base から head への差分の指紋。パッチの内容（git patch-id。行番号は見ない）と、
/// ファイルごとのモード・状態・パス（patch-id が見ない部分）
fn fingerprint(dir: &std::path::Path, base: &str, head: &str) -> Option<(String, String)> {
    let patch = git_stdout(dir, &["diff", "--no-renames", "--binary", base, head])?;
    if patch.is_empty() {
        return None;
    }
    let id = git_with_stdin(dir, &["patch-id", "--verbatim"], &patch)?;
    let id = id.split_whitespace().next()?.to_string();
    let raw = git(
        dir,
        &["diff", "--no-renames", "--raw", "--no-abbrev", base, head],
    )?;
    let modes = raw
        .lines()
        .map(|l| {
            let (meta, path) = l.split_once('\t').unwrap_or((l, ""));
            let f: Vec<&str> = meta.split_whitespace().collect();
            // :旧モード 新モード 旧hash 新hash 状態。hash は base で変わるので捨てる
            format!(
                "{} {} {} {path}",
                f[0],
                f.get(1).unwrap_or(&""),
                f.get(4).unwrap_or(&"")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some((id, modes))
}

fn git_stdout(dir: &std::path::Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = crate::git::run(dir, args, None)?;
    out.status.success().then_some(out.stdout)
}

fn git_with_stdin(dir: &std::path::Path, args: &[&str], input: &[u8]) -> Option<String> {
    let out = crate::git::run(dir, args, Some(input))?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// レビューを 1 度も受けていない PR の deny の理由
fn never_reviewed_reason(head_sha: &str, copilot_check_failed: bool, url: &str) -> String {
    let why = if copilot_check_failed {
        format!(
            "最後の push ({}) でレビューが実行されていません（チェックが失敗。レビュー用トークンの枯渇や内部エラーが考えられます。/gh-actions-check {url} で原因を確かめられます）。",
            short(head_sha)
        )
    } else {
        String::new()
    };
    format!(
        "{why}この PR はレビュー（失敗していない自動レビューか、ローカルレビューの記録）を 1 度も受けていません。1 ラウンド目のレビューは省けません。\
         /gh-pr-review の Step 6 の「ローカルレビュー」の回し方でローカルの /code-review を回して、PR の worktree で ~/.claude/skills/gh-pr-review/scripts/record-local-review.sh {url} <SHA> <high> <medium> <low> [--finding <指摘 1 件の要旨>]... を実行して記録するか、\
         ~/.claude/skills/gh-pr-review/scripts/request-rereview.sh {url} で再レビューを依頼してください（次の一手は ~/.claude/skills/gh-pr-review/scripts/decide-next.sh {url} で決めます）。\
         指摘に対応してからマージしてください"
    )
}

/// マージで head のブランチが消える理由
enum Deletion {
    /// --delete-branch（false を表す値でない）
    Flag,
    /// リポジトリの delete_branch_on_merge が true
    Setting,
    /// 設定を読めない（null を含む）。積み重ねた PR を確かめる側に倒し、消えるとみなす
    Unknown,
}

/// マージで head のブランチが消えるか。消えなければ None。--delete-branch の値は、gh（strconv.ParseBool）が false と読む
/// 値のときだけ消さないとみなす。変数から展開される形（$D）は数えない: 語だけでは --body の値などと見分けられず、数えると
/// 積み重ねた PR の無いマージにも検査の問い合わせを追加する
fn branch_deletion(
    dir: &std::path::Path,
    host: Option<&str>,
    args: &[Arg],
    owner: &str,
    name: &str,
) -> Option<Deletion> {
    let flag = args.iter().any(|a| {
        let t = a.text.as_str();
        match t
            .strip_prefix("--delete-branch")
            .or_else(|| t.strip_prefix("-d"))
        {
            Some("") => true,
            Some(v) => match v.strip_prefix('=') {
                Some(value) => !matches!(value, "false" | "0" | "f" | "F" | "FALSE" | "False"),
                None => false,
            },
            None => false,
        }
    });
    if flag {
        return Some(Deletion::Flag);
    }
    match gh::gh_on(
        dir,
        host,
        &[
            "api",
            &format!("repos/{owner}/{name}"),
            "--jq",
            ".delete_branch_on_merge",
        ],
    )
    .as_deref()
    .map(str::trim)
    {
        Ok("false") => None,
        Ok("true") => Some(Deletion::Setting),
        _ => Some(Deletion::Unknown),
    }
}

/// head のブランチ（`head_ref`）を base にした開いている PR があれば、その base を先に付け替えさせる deny の理由。
/// 探せなければ、確認できない理由（ほかの GitHub の読み取りと同じく止める）
fn stacked_prs_reason(
    dir: &std::path::Path,
    host: Option<&str>,
    owner: &str,
    name: &str,
    head_ref: &str,
    base_ref: &str,
    deletion: &Deletion,
) -> Option<String> {
    // 案内の -R は、GH_HOST を付けずに打っても同じホストへつなぐよう、github.com のほかはホストを書く
    let repo = match host {
        Some(host) if host != crate::github::DEFAULT_HOST => format!("{host}/{owner}/{name}"),
        _ => format!("{owner}/{name}"),
    };
    let Ok(out) = gh::gh_on(
        dir,
        host,
        &[
            "pr",
            "list",
            "-R",
            &repo,
            "--base",
            head_ref,
            "--state",
            "open",
            "--json",
            "number",
            "--jq",
            ".[].number",
        ],
    ) else {
        return Some(format!(
            "{head_ref} を base にした開いている PR を確認できません（gh pr list が失敗）"
        ));
    };
    let numbers: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if numbers.is_empty() {
        return None;
    }
    let base = if base_ref.is_empty() {
        "<マージする PR の base>"
    } else {
        base_ref
    };
    let listed: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    let commands: Vec<String> = numbers
        .iter()
        .map(|n| {
            format!(
                "  gh pr edit {n} --base {} -R {}",
                crate::shell::sh_word(base),
                crate::shell::sh_word(&repo)
            )
        })
        .collect();
    let cause = match deletion {
        Deletion::Flag => "このマージでは --delete-branch で",
        Deletion::Setting => {
            "このリポジトリはマージで head のブランチを消す設定（delete_branch_on_merge）なので"
        }
        Deletion::Unknown => {
            "リポジトリの delete_branch_on_merge の設定を読めないので、消えるとみなすと"
        }
    };
    Some(format!(
        "head のブランチ {head_ref} を base にした開いている PR があります（{}）。{cause} {head_ref} が消え、\
         GitHub はそれを base にした開いている PR を閉じます。閉じた PR は、消えたブランチを戻さない限り開き直せず、base を付け替えられません。\
         先に次のコマンドで上の PR の base を付け替えてから（要らない PR なら閉じてから）、マージしてください:\n{}",
        listed.join(", "),
        commands.join("\n")
    ))
}

/// head がレビューに覆われていない PR に伝える文。`bot` は失敗していない bot のレビューの対象、`local` は最後の
/// ローカルレビューの記録の SHA と High の有無。伝えることが無ければ None（変わったのが挙動を変えないファイルだけ）
fn stale_review_context(
    dir: &std::path::Path,
    head_sha: &str,
    bot: Option<String>,
    local: Option<(&str, bool)>,
    files: Option<&[String]>,
) -> Option<String> {
    let high = local.is_some_and(|(_, h)| h);
    // レビュー済みの head のうち、そこから変わったファイルが最も少ないもの（head に最も近いレビュー）
    let mut best: Option<(String, Option<Vec<String>>)> = None;
    let candidates = bot
        .into_iter()
        .chain(local.map(|(s, _)| s.to_string()))
        .filter(|s| s != head_sha);
    for sha in candidates {
        let changed = changed_since(dir, &sha, head_sha, files);
        let better = match (&best, &changed) {
            (None, _) => true,
            (Some((_, None)), Some(_)) => true,
            (Some((_, Some(b))), Some(c)) => c.len() < b.len(),
            _ => false,
        };
        if better {
            best = Some((sha, changed));
        }
    }
    let mut parts = Vec::new();
    if high {
        parts.push("最後のローカルレビューの記録に High が残っています。".to_string());
    }
    match &best {
        Some((sha, Some(changed))) if !changed.is_empty() => {
            let shown: Vec<String> = changed.iter().take(10).map(|p| format!("  {p}")).collect();
            let more = match changed.len().saturating_sub(10) {
                0 => String::new(),
                n => format!("\n  …ほか {n} 件"),
            };
            parts.push(format!(
                "最後の push ({}) を覆うレビューがありません。レビュー済み: {}。その後に変わった、挙動を変えうる PR のファイル（{} 件）:\n{}{more}\n",
                short(head_sha),
                short(sha),
                changed.len(),
                shown.join("\n")
            ));
        }
        Some((_, Some(_))) => {}
        Some((sha, None)) => parts.push(format!(
            "最後の push ({}) を覆うレビューがありません。レビュー済み: {}。その後に変わったファイルは確かめられません（コミットか PR の変更ファイルを取得できない）。",
            short(head_sha),
            short(sha)
        )),
        None => {}
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(
        "マージは止めません。この変更にもう 1 ラウンド行うかは、修正の大きさと危険で決めます（/git-merge の「直す指摘の基準」の「終わり」の項）。\
         行わなかったなら、その理由がマージの本文の Impact にあるかを確かめ、無ければユーザーに伝えてください。"
            .to_string(),
    );
    Some(parts.concat())
}

fn is_ok_conclusion(c: &Value) -> bool {
    matches!(c.as_str(), Some("success" | "neutral" | "skipped"))
}

impl Rule for PreMergeCheck {
    fn name(&self) -> &'static str {
        "pre-merge-check"
    }

    fn check(&self, input: &Input, shell: &Shell) -> Vec<Finding> {
        let mut contexts: Vec<Finding> = Vec::new();
        for cmd in shell.commands() {
            let Some(args) = cmd.gh_subcommand(&["pr", "merge"]) else {
                continue;
            };
            if asks_help(args) {
                continue;
            }
            let mut reasons: Vec<String> = Vec::new();

            let mut dir = shell.target_dir(cmd, &input.cwd);
            if !dir.is_dir() {
                // 手元の cwd に戻して続ける検査は、接続先や対象のユーザーの PR に当たらないので混ぜない
                if shell.runs_under_ssh_or_login(cmd) {
                    return vec![Finding::Deny(
                        "ssh や sudo -i の中で走る gh は、手元の場所で検査できないため止めます"
                            .to_string(),
                    )];
                }
                reasons.push(format!(
                    "コマンド中の cd 先に移動できません: {}",
                    dir.display()
                ));
                dir = input.cwd.clone();
            }

            let repo = opt_value(args, &["-R", "--repo"]).map(|a| {
                a.text
                    .strip_prefix("--repo=")
                    .or_else(|| a.text.strip_prefix("-R="))
                    .unwrap_or(&a.text)
                    .to_string()
            });
            let mut repo_args: Vec<&str> = Vec::new();
            if let Some(r) = repo.as_deref() {
                repo_args.extend(["-R", r]);
            }

            // コマンドの文字列だけで決まる理由の数。前のコマンドの実行で変わりえない（ファイルや GitHub の状態を読まない）
            // ので、これだけで拒むときは投げ直しの案内を付けない
            let mut text_reasons = 0;

            // --- 1. マージ方式 ---
            if has_flag(args, &["--squash", "-s", "--rebase", "-r"]) {
                reasons.push(
                    "--squash / --rebase は禁止です。--merge（マージコミット方式）を使ってください"
                        .to_string(),
                );
                text_reasons += 1;
            } else if !has_flag(args, &["--merge", "-m"]) {
                reasons.push(
                    "--merge を明示してください（マージ方式の既定値に依存しない）".to_string(),
                );
                text_reasons += 1;
            }

            // --- 3. 本文形式 ---
            match body_text(args, &["--body", "-b"], &["--body-file", "-F"]) {
                Err(path) => reasons.push(unreadable_body_file(&path)),
                Ok(None) => {
                    reasons.push(
                        "--body でマージコミット本文を指定してください（## Why / ## What / ## Impact）"
                            .to_string(),
                    );
                    text_reasons += 1;
                }
                Ok(Some(body)) => {
                    let missing = missing_headings(&body, &["## Why", "## What", "## Impact"]);
                    if !missing.is_empty() {
                        reasons.push(format!(
                            "マージコミット本文に見出しがありません: {}",
                            missing.join(" ")
                        ));
                        text_reasons += 1;
                    }
                }
            }

            // 変数は、同じ呼び出しの代入からも展開しない。代入の位置とスコープ、for や read での変更、語の分割を読み違えると、
            // 検査した PR と違う PR を gh がマージする（例: `U=34 gh pr merge $U` は cwd のブランチの PR をマージする）
            let selector = match pr_selector(args) {
                None => None,
                Some(arg) if arg.pieces.iter().all(|p| matches!(p, Piece::Lit(_))) => {
                    Some(arg.text.clone())
                }
                // 下の検査はどれも読めないので、PR の状態の理由を並べず、書き方だけを示す
                Some(arg) => {
                    let hint = match help_hint(args, "gh pr merge") {
                        Some(hint) => format!("\n{hint}"),
                        None if reasons.len() > text_reasons => earlier_commands_hint(shell, cmd),
                        None => String::new(),
                    };
                    reasons.push(format!(
                        "PR の指定 {} は、hook が変数を展開せずに読むので、対象の PR が分かりません。PR の URL をそのまま書いてください",
                        arg.text
                    ));
                    return vec![Finding::Deny(format!("{}{hint}", reasons.join("\n")))];
                }
            };

            // --- 4. CI チェック ---
            let mut view_args: Vec<&str> = vec!["pr", "view"];
            view_args.extend(repo_args.iter().copied());
            if let Some(r) = selector.as_deref() {
                view_args.push(r);
            }
            // 項目は末尾に追加する（テストの偽 gh が `--json` の値の前方一致で応答する）
            view_args.extend([
                "--json",
                "number,headRefOid,reviewDecision,baseRefName,url,headRefName,isCrossRepository",
            ]);
            let pr_meta: Option<Value> = gh::gh(&dir, &view_args)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok());

            // 対象リポジトリ（base）。check-run と review thread はどちらも base 側に紐づく。gh が解いた PR の url の
            // リポジトリを使う（URL で渡した PR は、-R や cwd のリポジトリと違いうる）。url を読めなければ -R か cwd
            let url_pr = pr_meta
                .as_ref()
                .and_then(|m| m["url"].as_str())
                .and_then(|u| pr_url::parse_resolved(u).ok());
            let url_repo = url_pr.as_ref().map(|pr| pr.repo.clone());
            let host = pr_host(
                url_pr.as_ref().map(|pr| pr.host.as_str()),
                repo.as_deref(),
                std::env::var("GH_HOST").ok().as_deref(),
                || {
                    gh::gh(&dir, &["repo", "view", "--json", "url", "--jq", ".url"])
                        .ok()
                        .and_then(|u| {
                            crate::github::host_and_path(u.trim())
                                .map(|(h, _)| crate::github::without_port(h).to_ascii_lowercase())
                        })
                },
            );
            let host = host.as_deref();
            // 案内の URL のホストとポート（PR の url のポートを残す）。owner と name を cwd の gh repo view で読めたなら
            // url も読めるので、ホストが分からないのは gh repo view も失敗したとき（owner と name も空で、案内に URL を
            // 書かない）
            let url_authority = url_pr.as_ref().map_or_else(
                || host.unwrap_or(crate::github::DEFAULT_HOST).to_string(),
                |pr| pr.authority().to_string(),
            );
            let unlisted = unlisted_host_reason(host, &crate::github::Hosts::from_env());
            let host_unlisted = unlisted.is_some();
            reasons.extend(unlisted);
            let (owner, name) = match url_repo.as_deref().or(repo.as_deref()) {
                Some(r) => {
                    let (o, n) = split_repo(r);
                    (o.to_string(), n.to_string())
                }
                None => (
                    gh::gh(
                        &dir,
                        &["repo", "view", "--json", "owner", "--jq", ".owner.login"],
                    )
                    .unwrap_or_default(),
                    gh::gh(&dir, &["repo", "view", "--json", "name", "--jq", ".name"])
                        .unwrap_or_default(),
                ),
            };

            let mut head_sha = String::new();
            let mut copilot_check_failed = false;
            if !owner.is_empty()
                && !name.is_empty()
                && let Some(meta) = pr_meta.as_ref()
            {
                head_sha = meta["headRefOid"].as_str().unwrap_or("").to_string();
                let check_runs = gh::gh_on(
                    &dir,
                    host,
                    &[
                        "api",
                        "--paginate",
                        &format!("repos/{owner}/{name}/commits/{head_sha}/check-runs?per_page=100"),
                        "--jq",
                        ".check_runs[] | {name, status, conclusion}",
                    ],
                )
                .ok()
                .and_then(|s| json_stream(&s));
                let statuses = gh::gh_on(
                    &dir,
                    host,
                    &[
                        "api",
                        &format!("repos/{owner}/{name}/commits/{head_sha}/status"),
                        "--jq",
                        "[.statuses[] | {name: .context, status: (if .state == \"pending\" then \"in_progress\" else \"completed\" end), conclusion: .state}]",
                    ],
                )
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_array().cloned());
                match (check_runs, statuses) {
                    (Some(runs), Some(st)) => {
                        let all: Vec<Value> = runs.into_iter().chain(st).collect();
                        let pending: Vec<&Value> =
                            all.iter().filter(|c| c["status"] != "completed").collect();
                        if !pending.is_empty() {
                            let mut names: Vec<String> = pending
                                .iter()
                                .map(|c| c["name"].as_str().unwrap_or("").to_string())
                                .collect();
                            names.sort();
                            names.dedup();
                            reasons.push(format!(
                                "実行中/待機中のチェックがあります ({}件): {}",
                                pending.len(),
                                names.join(", ")
                            ));
                        }
                        let all_failed: Vec<&Value> = all
                            .iter()
                            .filter(|c| {
                                c["status"] == "completed" && !is_ok_conclusion(&c["conclusion"])
                            })
                            .collect();
                        // Copilot のレビュー実行の失敗はコードの問題ではないので CI 失敗に
                        // 数えず、検証 8 でレビュー未実施として扱う
                        let is_copilot = |c: &&Value| {
                            c["name"]
                                .as_str()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .contains("copilot")
                        };
                        copilot_check_failed = all_failed.iter().any(is_copilot);
                        let failed: Vec<&Value> =
                            all_failed.into_iter().filter(|c| !is_copilot(c)).collect();
                        if !failed.is_empty() {
                            let mut names: Vec<String> = failed
                                .iter()
                                .map(|c| {
                                    format!(
                                        "{} ({})",
                                        c["name"].as_str().unwrap_or(""),
                                        c["conclusion"].as_str().unwrap_or("null")
                                    )
                                })
                                .collect();
                            names.sort();
                            names.dedup();
                            reasons.push(format!(
                                "失敗したチェックがあります ({}件): {}",
                                failed.len(),
                                names.join(", ")
                            ));
                        }
                    }
                    _ => reasons.push(
                        "CI チェック状態を取得できません（check-runs / status API が失敗）"
                            .to_string(),
                    ),
                }
            } else {
                reasons.push("PR またはリポジトリの情報を取得できません（gh pr view / gh repo view が失敗。PR の指定・リポジトリ指定・認証・ネットワークを確認）".to_string());
            }

            // --- 5. レビュー判定 ---
            let decision = pr_meta
                .as_ref()
                .and_then(|m| m["reviewDecision"].as_str())
                .unwrap_or("")
                .to_string();
            if decision == "CHANGES_REQUESTED" {
                reasons.push("レビューで変更が要求されています (CHANGES_REQUESTED)".to_string());
            }
            if decision == "REVIEW_REQUIRED" {
                reasons.push("必須レビューが未完了です (REVIEW_REQUIRED)".to_string());
            }

            // --- 6. 未解決レビュースレッド ---
            // Copilot のレビューは COMMENTED で提出され reviewDecision を変えないため、
            // 指摘への対応漏れはスレッドの resolve 状態で判定する
            // gh が解いた PR の番号。読めなければ、番号で渡された指定を使う
            let pr_number = pr_meta
                .as_ref()
                .and_then(|m| m["number"].as_u64())
                .map(|n| n.to_string())
                .or_else(|| {
                    selector
                        .clone()
                        .filter(|s| s.chars().all(|c| c.is_ascii_digit()))
                });
            match pr_number.as_deref() {
                None => reasons.push("対象 PR を特定できません（PR の URL を渡すか、PR のあるブランチで実行してください）".to_string()),
                Some(number) => {
                    let unresolved = gh::gh_on(
                        &dir,
                        host,
                        &[
                            "api",
                            "graphql",
                            "--paginate",
                            "-F",
                            &format!("owner={owner}"),
                            "-F",
                            &format!("name={name}"),
                            "-F",
                            &format!("number={number}"),
                            "-f",
                            "query=\n    query($owner: String!, $name: String!, $number: Int!, $endCursor: String) {\n      repository(owner: $owner, name: $name) {\n        pullRequest(number: $number) {\n          reviewThreads(first: 100, after: $endCursor) {\n            pageInfo { hasNextPage endCursor }\n            nodes { isResolved path }\n          }\n        }\n      }\n    }",
                            "--jq",
                            "[.data.repository.pullRequest.reviewThreads.nodes[] | select(.isResolved | not) | .path]",
                        ],
                    )
                    .ok()
                    .and_then(|s| json_stream(&s))
                    .and_then(|pages| {
                        // ページごとの配列を 1 つにまとめる。配列以外が混じれば失敗扱い
                        let mut paths: Vec<String> = Vec::new();
                        for p in pages {
                            let arr = p.as_array()?;
                            paths.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                        }
                        Some(paths)
                    });
                    match unresolved {
                        None => reasons.push("未解決レビュースレッドを確認できませんでした（gh api graphql が失敗）".to_string()),
                        Some(paths) if !paths.is_empty() => {
                            let mut uniq = paths.clone();
                            uniq.sort();
                            uniq.dedup();
                            reasons.push(format!(
                                "未解決のレビュースレッドがあります ({}件): {}。対応して返信し、resolve-thread.sh で resolve してください",
                                paths.len(),
                                uniq.join(", ")
                            ));
                        }
                        Some(_) => {}
                    }
                }
            }

            let base_ref = pr_meta
                .as_ref()
                .and_then(|m| m["baseRefName"].as_str())
                .unwrap_or("")
                .to_string();

            // --- 7. base からの遅れ ---
            if !owner.is_empty() && !name.is_empty() && pr_meta.is_some() {
                let behind = if base_ref.is_empty() || head_sha.is_empty() {
                    None
                } else {
                    gh::gh_on(
                        &dir,
                        host,
                        &[
                            "api",
                            &format!(
                                "repos/{owner}/{name}/compare/{}...{head_sha}",
                                uri_encode(&base_ref)
                            ),
                            "--jq",
                            ".behind_by",
                        ],
                    )
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                };
                match behind {
                    None => reasons.push("base ブランチとの差を確認できません（compare API が失敗）".to_string()),
                    Some(n) if n > 0 => reasons.push(format!(
                        "head が {base_ref} より {n} コミット遅れています。origin/{base_ref} にリベースして --force-with-lease で push し直してからマージしてください。最後のローカルレビューの記録に High が無く、PR の差分がその記録のコミットから変わっていなければ（記録の後がリベースだけなら）、記録は新しい head に引き継がれるので、この検査のための /code-review の回し直しも、記録の付け直しも要りません"
                    )),
                    Some(_) => {}
                }
            }

            // --- 8. PR がレビューを 1 度は受けているか ---
            // push だけでは再レビューは走らない（requested_reviewers での依頼が要る）。
            // 1 度もレビューを受けていない PR だけを止め、head がレビューに覆われていなければ、
            // その後に変わったファイルを伝える（もう 1 ラウンド行うかはモデルが決める）。
            // bot レビューが 1 件も無いリポジトリ（自動レビュー未設定）では検査しない
            if !owner.is_empty()
                && !name.is_empty()
                && !head_sha.is_empty()
                && let Some(number) = pr_number.as_deref()
            {
                // base の先頭（API）は、bot のレビューと記録のどちらの比較元にも使うので 1 回だけ取る
                let base_tip_cell = std::cell::OnceCell::new();
                let tip = || {
                    base_tip_cell
                        .get_or_init(|| base_tip(&dir, host, &owner, &name, &base_ref))
                        .clone()
                };
                // PR の変更ファイルは、文書だけかと、伝えるファイルの絞り込みのどちらにも使うので 1 回だけ取る
                let files_cell = std::cell::OnceCell::new();
                let files = || {
                    files_cell
                        .get_or_init(|| pr_files(&dir, host, &owner, &name, number))
                        .as_deref()
                };
                let reviewed = gh::gh_on(
                    &dir,
                    host,
                    &[
                        "api",
                        "--paginate",
                        &format!("repos/{owner}/{name}/pulls/{number}/reviews"),
                        "--jq",
                        "[.[] | select(.user.type == \"Bot\") | .commit_id] | last // \"\"",
                    ],
                )
                .ok()
                // --paginate はページごとに --jq を適用するため複数行になりうる。
                // レビューは提出順に返るので最後の非空行が最新の bot レビュー
                .map(|s| {
                    s.lines()
                        .map(str::trim)
                        .rfind(|l| !l.is_empty())
                        .unwrap_or("")
                        .to_string()
                });
                let url = format!("https://{url_authority}/{owner}/{name}/pull/{number}");
                let successful_cell = std::cell::OnceCell::new();
                let successful = || {
                    successful_cell
                        .get_or_init(|| last_successful_review(&dir, host, &owner, &name, number))
                        .clone()
                };
                match reviewed {
                    None => reasons.push(
                        "自動レビューの対象コミットを確認できませんでした（reviews API が失敗）"
                            .to_string(),
                    ),
                    // レビューが 1 件も無い場合、通常は「自動レビューが無いリポジトリ」なので
                    // 検査しない。ただしチェックが失敗しているなら初回レビューが走らなかった
                    // ということなので、下の分岐でレビュー未実施として報告する
                    Some(sha) if sha.is_empty() && !copilot_check_failed => {}
                    // どの判定も失敗していない bot のレビューで行う。失敗したレビューも commit_id を持つので、
                    // 最後の bot のレビュー（reviewed）で判定すると、レビューを受けていない head を通す
                    Some(_) => {
                        let succ = successful();
                        // bot のレビューが head を見ている、文書だけの PR で 1 度レビューが成功している（ADR-0004）、
                        // リベースだけで hash が変わった head（ADR-0021）は、何も伝えずに通す
                        let covered = succ.as_ref().ok().cloned().flatten().is_some_and(|s| {
                            s == head_sha
                                || is_docs_only(files())
                                || tip().is_some_and(|b| same_pr_diff(&dir, &b, &s, &head_sha))
                        });
                        if !covered {
                            match local_review_marks(&dir, host, &owner, &name, number) {
                                Err(()) => reasons.push(
                                    "ローカルレビューの記録を確認できませんでした（issues/comments API が失敗）"
                                        .to_string(),
                                ),
                                // head のローカルレビューの記録があれば（記録の SHA から rebase だけした head も。ADR-0059）、
                                // Copilot のレビューの有無・到着・チェックの失敗を問わず通す（ADR-0043）
                                Ok(marks) if marks_cover(&dir, &marks, &head_sha, tip) => {}
                                Ok(marks) => match succ {
                                    Err(()) => reasons.push(
                                        "失敗していない自動レビューを確認できませんでした（reviews API が失敗）"
                                            .to_string(),
                                    ),
                                    Ok(bot) => {
                                        let local = last_local_record(&marks, &head_sha);
                                        if bot.is_none() && local.is_none() {
                                            reasons.push(never_reviewed_reason(
                                                &head_sha,
                                                copilot_check_failed,
                                                &url,
                                            ));
                                        } else if let Some(c) = stale_review_context(
                                            &dir, &head_sha, bot, local, files(),
                                        ) {
                                            contexts.push(Finding::Context(c));
                                        }
                                    }
                                },
                            }
                        }
                    }
                }
            }

            // --- 9. トピックが 1 つか（新しい ADR の数）---
            // 変更ファイルの status が added のものだけ数える（既存の ADR の変更・改名は数えない）
            if !owner.is_empty()
                && !name.is_empty()
                && shell.escape("ALLOW_MULTI_TOPIC") != Escape::Given
                && let Some(number) = pr_number.as_deref()
            {
                match gh::gh_on(
                    &dir,
                    host,
                    &[
                        "api",
                        "--paginate",
                        &format!("repos/{owner}/{name}/pulls/{number}/files"),
                        "--jq",
                        ".[] | [.status, .filename] | @tsv",
                    ],
                ) {
                    Err(()) => reasons.extend(apply_escape_to_reasons(
                        shell.escape("ALLOW_MULTI_TOPIC"),
                        "ALLOW_MULTI_TOPIC",
                        vec![
                            "PR の変更ファイルを取得できず、新しい ADR の数を確認できません（pulls/files API が失敗）"
                                .to_string(),
                        ],
                    )),
                    Ok(s) => {
                        let adrs: Vec<String> = s
                            .lines()
                            .filter_map(|l| l.split_once('\t'))
                            .filter(|(status, path)| *status == "added" && is_adr_path(path))
                            .map(|(_, path)| path.to_string())
                            .collect();
                        reasons.extend(apply_escape_to_reasons(
                            shell.escape("ALLOW_MULTI_TOPIC"),
                            "ALLOW_MULTI_TOPIC",
                            multi_topic_reason(&adrs, |path| {
                                // PR の head の内容を読む（ブランチを手元に持たないこともある）
                                gh::gh_on(
                                    &dir,
                                    host,
                                    &[
                                        "api",
                                        &contents_endpoint(&owner, &name, path, &head_sha),
                                        "-H",
                                        "Accept: application/vnd.github.raw",
                                    ],
                                )
                                .ok()
                            })
                            .into_iter()
                            .collect(),
                        ));
                    }
                }
            }

            // --- 10. head のブランチを base にした開いている PR（積み重ねた PR）---
            // fork からの PR は数えない。--delete-branch で消えるのは fork の側のブランチで、base のリポジトリの
            // 同じ名前のブランチを base にした PR は閉じられない。head のブランチを消さないマージでは、上の PR の付け替えの
            // コマンドは post-merge-cleanup が示す
            if !owner.is_empty()
                && !name.is_empty()
                && let Some(meta) = pr_meta.as_ref()
                && meta["isCrossRepository"].as_bool() != Some(true)
                && let Some(deletion) = branch_deletion(&dir, host, args, &owner, &name)
            {
                let head_ref = meta["headRefName"].as_str().unwrap_or("");
                if head_ref.is_empty() {
                    reasons.push("head のブランチ名を取得できず、それを base にした開いている PR を確認できません（gh pr view の headRefName が空）".to_string());
                } else {
                    reasons.extend(stacked_prs_reason(
                        &dir, host, &owner, &name, head_ref, &base_ref, &deletion,
                    ));
                }
            }

            if !reasons.is_empty() {
                if let Some(hint) = help_hint(args, "gh pr merge") {
                    return vec![Finding::Deny(format!("{}\n{hint}", reasons.join("\n")))];
                }
                // 診断は cwd のリポジトリで読むので、PR が分かれば URL で渡す（ADR-0032）
                let target = match pr_number.as_deref() {
                    // 一覧に無いホストの URL は gh-actions-check も受けないので、案内に書かない
                    Some(number) if !host_unlisted && !owner.is_empty() && !name.is_empty() => {
                        format!(" https://{url_authority}/{owner}/{name}/pull/{number}")
                    }
                    _ => String::new(),
                };
                return vec![Finding::Deny(format!(
                    "{}{}\n\n/gh-actions-check{target} で状況を診断してください。",
                    reasons.join("\n"),
                    if reasons.len() > text_reasons {
                        earlier_commands_hint(shell, cmd)
                    } else {
                        String::new()
                    }
                ))];
            }
        }
        contexts
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn never_reviewed_reason_points_to_the_local_review_of_step_6() {
        // マージの直前に止められた人が、記録の手順をスキルの中で探さずに済むよう、その節を指す
        let url = "https://github.com/o/r/pull/1";
        for failed in [false, true] {
            let reason = super::never_reviewed_reason("abc1234abc", failed, url);
            assert!(
                reason.contains("/gh-pr-review の Step 6 の「ローカルレビュー」"),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_pr_on_a_host_that_is_not_listed_is_stopped_with_the_variable_to_set() {
        use crate::github::Hosts;
        let reason = unlisted_host_reason(Some("ghe.corp"), &Hosts::with("")).unwrap();
        assert!(reason.contains("ghe.corp"), "{reason}");
        assert!(reason.contains("CLAUDE_HOOKS_GITHUB_HOSTS"), "{reason}");
        assert_eq!(
            unlisted_host_reason(Some("ghe.corp"), &Hosts::with("ghe.corp")),
            None
        );
        assert_eq!(
            unlisted_host_reason(Some("github.com"), &Hosts::with("")),
            None
        );
        assert_eq!(unlisted_host_reason(None, &Hosts::with("")), None);
    }

    #[test]
    fn split_repo_strips_one_dot_git() {
        assert_eq!(super::split_repo("octo/x.git.git"), ("octo", "x.git"));
    }

    #[test]
    fn the_host_of_the_url_that_gh_resolved_comes_first() {
        let cwd = || -> Option<String> { panic!("cwd を読まない") };
        assert_eq!(
            pr_host(Some("ghe.corp"), Some("octo/repo"), None, cwd).as_deref(),
            Some("ghe.corp")
        );
    }

    #[test]
    fn r_without_a_host_is_resolved_like_gh_with_gh_host_or_github_com() {
        let cwd = || -> Option<String> { panic!("cwd を読まない") };
        assert_eq!(
            pr_host(None, Some("octo/repo"), Some("GHE.corp"), cwd).as_deref(),
            Some("ghe.corp")
        );
        assert_eq!(
            pr_host(None, Some("octo/repo"), None, cwd).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            pr_host(None, Some("octo/repo"), Some(""), cwd).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            pr_host(None, Some("ghe.corp:8443/octo/repo"), Some("x.corp"), cwd).as_deref(),
            Some("ghe.corp")
        );
    }

    #[test]
    fn without_r_the_host_of_the_cwd_repository_is_used() {
        assert_eq!(
            pr_host(None, None, Some("x.corp"), || Some("cwd.corp".to_string())).as_deref(),
            Some("cwd.corp")
        );
        assert_eq!(pr_host(None, None, None, || None), None);
    }

    #[test]
    fn repo_host_is_the_host_of_r_without_its_port() {
        assert_eq!(
            repo_host("https://ghe.corp:8443/octo/repo").as_deref(),
            Some("ghe.corp")
        );
        assert_eq!(repo_host("GHE.corp/octo/repo").as_deref(), Some("ghe.corp"));
        assert_eq!(repo_host("octo/repo"), None);
    }

    #[test]
    fn split_repo_reads_owner_repo_host_and_url_forms() {
        use super::split_repo;
        assert_eq!(split_repo("octo/repo"), ("octo", "repo"));
        assert_eq!(split_repo("github.com/octo/repo"), ("octo", "repo"));
        assert_eq!(
            split_repo("https://github.com/octo/repo.git"),
            ("octo", "repo")
        );
        assert_eq!(split_repo("repo"), ("", ""));
        assert_eq!(split_repo("https://foo"), ("", ""));
        // GHE のホストも、github.com と同じく検査の対象にする（素通りさせない）
        assert_eq!(split_repo("ghe.example.com/octo/repo"), ("octo", "repo"));
        assert_eq!(
            split_repo("https://ghe.example.com/octo/repo"),
            ("octo", "repo")
        );
    }

    use super::*;
    use crate::shell::Shell;

    #[test]
    fn pr_selector_skips_option_values_and_stops_at_body() {
        let selector = |cmd: &str| {
            let cs = Shell::parse(cmd).commands().to_vec();
            pr_selector(cs[0].gh_subcommand(&["pr", "merge"]).unwrap()).map(|a| a.text.clone())
        };
        assert_eq!(
            selector("gh pr merge -R owner/repo 12 --merge --body \"PR 99\"").as_deref(),
            Some("12")
        );
        assert_eq!(selector("gh pr merge --merge --subject 'x 7'"), None);
        // URL とブランチ名も、解かずにそのまま返す
        assert_eq!(
            selector("gh pr merge https://github.com/octo/repo/pull/34 --merge --body 'x'")
                .as_deref(),
            Some("https://github.com/octo/repo/pull/34")
        );
        assert_eq!(
            selector("gh pr merge --merge feat/x --delete-branch").as_deref(),
            Some("feat/x")
        );
        // 値を取るフラグの値は指定にせず、本文の後ろの指定も読む
        assert_eq!(
            selector("gh pr merge --match-head-commit 555 -A me@example.com 34 --merge").as_deref(),
            Some("34")
        );
        assert_eq!(
            selector("gh pr merge --merge --body 'PR 99' https://github.com/octo/repo/pull/34")
                .as_deref(),
            Some("https://github.com/octo/repo/pull/34")
        );
    }

    #[test]
    fn contents_endpoint_encodes_each_path_segment() {
        assert_eq!(
            contents_endpoint("o", "r", "docs/adr/0002-a b#c?.md", "abc"),
            "repos/o/r/contents/docs/adr/0002-a%20b%23c%3F.md?ref=abc"
        );
    }

    #[test]
    fn uri_encode_matches_jq_uri() {
        assert_eq!(uri_encode("release/x"), "release%2Fx");
        assert_eq!(uri_encode("main"), "main");
    }

    #[test]
    fn json_stream_reads_concatenated_values() {
        let v = json_stream("{\"a\":1}\n{\"a\":2}\n").unwrap();
        assert_eq!(v.len(), 2);
        assert!(json_stream("not json").is_none());
    }

    #[test]
    fn rebase_source_is_the_last_record_when_it_has_no_high() {
        let marks = "<!-- local-review sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa high=1 medium=0 low=0 -->\n\
                     <!-- local-review sha=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb high=0 medium=2 low=1 -->";
        assert_eq!(
            local_review_rebase_source(marks),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn rebase_source_is_none_when_the_last_record_has_high() {
        // 同じ差分を回し直して見つけた High を、前の High の無い記録で隠さない
        let marks = "<!-- local-review sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa high=0 medium=0 low=0 -->\n\
                     <!-- local-review sha=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb high=1 medium=0 low=0 -->";
        assert_eq!(local_review_rebase_source(marks), None);
        let marks = "<!-- local-review sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa high=10 medium=0 low=0 -->";
        assert_eq!(local_review_rebase_source(marks), None);
    }

    #[test]
    fn rebase_source_is_none_when_the_last_record_is_malformed() {
        // 形は record-local-review.sh が書く完全な 16 進の小文字の SHA。短い SHA は別のコミットに解けうる
        for sha in [
            "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC",
            "abc1234",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0",
            "",
        ] {
            let marks = format!(
                "<!-- local-review sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa high=0 medium=0 low=0 -->\n\
                 <!-- local-review sha={sha} high=0 medium=0 low=0 -->"
            );
            assert_eq!(local_review_rebase_source(&marks), None, "{sha}");
        }
    }

    #[test]
    fn the_record_that_record_local_review_writes_covers_its_head() {
        let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let dir = std::path::Path::new(".");
        let never = || -> Option<String> {
            panic!("記録が head を覆うなら、リベースを確かめない")
        };
        assert!(marks_cover(
            dir,
            &local_review_mark(head, 0, 2, 1),
            head,
            never
        ));
        assert!(!marks_cover(
            dir,
            &local_review_mark(head, 1, 0, 0),
            head,
            || None
        ));
        assert_eq!(
            local_review_rebase_source(&local_review_mark(head, 0, 0, 0)),
            Some(head)
        );
    }

    #[test]
    fn rebase_source_is_none_without_records() {
        assert_eq!(local_review_rebase_source(""), None);
    }

    /// 一時ディレクトリの git リポジトリ。origin/main は refs/remotes/origin/main を直に置いて作る
    struct Repo(std::path::PathBuf);

    impl Repo {
        fn new(tag: &str) -> Repo {
            let dir = std::env::temp_dir().join(format!(
                "claude-hooks-same-pr-diff-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let r = Repo(dir);
            r.git(&["init", "-q", "-b", "main"]);
            r.git(&["config", "user.email", "t@example.com"]);
            r.git(&["config", "user.name", "t"]);
            r.git(&["config", "commit.gpgsign", "false"]);
            r.git(&["config", "core.hooksPath", "/dev/null"]);
            r
        }

        fn git(&self, args: &[&str]) -> String {
            crate::git::git(&self.0, args).unwrap_or_else(|| panic!("git {args:?} failed"))
        }

        fn write(&self, path: &str, body: &str) {
            std::fs::write(self.0.join(path), body).unwrap();
        }

        fn commit(&self, msg: &str) -> String {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", msg]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// origin/main を今の HEAD に合わせる
        fn publish_main(&self) {
            let head = self.git(&["rev-parse", "HEAD"]);
            self.git(&["update-ref", "refs/remotes/origin/main", &head]);
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const LONG: &str = "a1\na2\na3\na4\na5\na6\na7\na8\na9\na10\na11\na12\na13\na14\na15\n";

    /// 初期状態（main）に PR のコミットを積み、old とする。main を進めてから PR を載せ替えた new を返す
    /// `pr_edit` は PR の変更、`main_edit` は main が進む内容、`redo` は載せ替えた先で PR を作り直す関数
    fn rebase_case(
        tag: &str,
        pr_edit: impl Fn(&Repo),
        main_edit: impl Fn(&Repo),
        redo: impl Fn(&Repo),
    ) -> (Repo, String, String) {
        let r = Repo::new(tag);
        r.write("long.txt", LONG);
        r.write("other.txt", "o\n");
        r.commit("base");
        r.publish_main();
        r.git(&["checkout", "-q", "-b", "pr"]);
        pr_edit(&r);
        let old = r.commit("pr");
        r.git(&["checkout", "-q", "main"]);
        main_edit(&r);
        r.commit("main moves");
        r.publish_main();
        r.git(&["checkout", "-q", "-b", "pr2"]);
        redo(&r);
        let new = r.commit("pr again");
        (r, old, new)
    }

    fn pr_edit_other(r: &Repo) {
        r.write("other.txt", "o\nPR\n");
    }

    #[test]
    fn rebase_onto_unrelated_change_is_same() {
        let (r, old, new) = rebase_case(
            "unrelated",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            pr_edit_other,
        );
        assert!(same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn rebase_onto_change_in_same_file_elsewhere_is_same() {
        // main も同じファイルの先頭を変える。PR は末尾（文脈は変わらない）
        let edit_tail = |r: &Repo| r.write("long.txt", &format!("{LONG}tail\n"));
        let (r, old, new) = rebase_case(
            "samefile",
            edit_tail,
            |r| r.write("long.txt", &LONG.replacen("a1\n", "A1\n", 1)),
            |r| {
                r.write(
                    "long.txt",
                    &format!("{}tail\n", LONG.replacen("a1\n", "A1\n", 1)),
                )
            },
        );
        assert!(same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn changed_content_is_not_same() {
        let (r, old, new) = rebase_case(
            "changed",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            |r| r.write("other.txt", "o\nPR\nEXTRA\n"),
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn dropped_change_is_not_same() {
        let (r, old, new) = rebase_case(
            "dropped",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            |r| r.write("third2.txt", "unrelated\n"),
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn same_lines_at_another_place_in_a_file_main_also_changed_is_not_same() {
        // 追加行は同じだが、位置が違う（コンフリクト解決で動かした）
        let (r, old, new) = rebase_case(
            "moved",
            |r| r.write("long.txt", &LONG.replacen("a3\n", "a3\nPR\n", 1)),
            |r| r.write("long.txt", &LONG.replacen("a1\n", "A1\n", 1)),
            |r| {
                r.write(
                    "long.txt",
                    &LONG
                        .replacen("a1\n", "A1\n", 1)
                        .replacen("a12\n", "a12\nPR\n", 1),
                )
            },
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn extra_file_in_new_is_not_same() {
        let (r, old, new) = rebase_case(
            "extrafile",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            |r| {
                pr_edit_other(r);
                r.write("sneaky.txt", "x\n");
            },
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    // Windows には実行の bit が無い
    #[cfg(unix)]
    #[test]
    fn mode_change_is_not_same() {
        let (r, old, new) = rebase_case(
            "mode",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            |r| {
                pr_edit_other(r);
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    r.0.join("other.txt"),
                    std::fs::Permissions::from_mode(0o755),
                )
                .unwrap();
            },
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn unknown_old_commit_is_not_same() {
        let (r, _old, new) = rebase_case(
            "unknown",
            pr_edit_other,
            |r| r.write("third.txt", "t\n"),
            pr_edit_other,
        );
        let bogus = "0123456789012345678901234567890123456789";
        let tip = r.git(&["rev-parse", "main"]);
        assert!(!same_pr_diff(&r.0, &tip, bogus, &new));
    }

    #[test]
    fn reverting_main_change_to_untouched_file_is_not_same() {
        // 旧 head は other.txt に触れない。main が変えた other.txt を、新 head が元に戻す
        let (r, old, new) = rebase_case(
            "revert-main",
            |r| r.write("pr.txt", "pr\n"),
            |r| r.write("other.txt", "o\nMAIN\n"),
            |r| {
                r.write("pr.txt", "pr\n");
                r.write("other.txt", "o\n");
            },
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn discarding_main_change_in_touched_file_is_not_same() {
        let (r, old, new) = rebase_case(
            "discard-main",
            |r| r.write("other.txt", "o\nPR\n"),
            |r| r.write("other.txt", "MAIN\no\n"),
            |r| r.write("other.txt", "o\nPR\n"),
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }

    #[test]
    fn stale_base_does_not_hide_reverting_main_change() {
        // 旧 head は A→B。main は A→C。新 head は C→B（main の変更を巻き戻す）。
        // 手元の origin/main が A のままでも、GitHub の今の先頭 C を base にして見分ける
        let r = Repo::new("stale");
        r.write("f.txt", "A\n");
        r.commit("base");
        r.publish_main();
        r.git(&["checkout", "-q", "-b", "pr"]);
        r.write("f.txt", "B\n");
        let old = r.commit("pr");
        r.git(&["checkout", "-q", "main"]);
        r.write("f.txt", "C\n");
        let tip = r.commit("main moves");
        r.git(&["checkout", "-q", "-b", "pr2"]);
        r.write("f.txt", "B\n");
        let new = r.commit("pr again");
        assert!(!same_pr_diff(&r.0, &tip, &old, &new));
    }

    // Windows のファイル名には `:` と `*` を使えない
    #[cfg(unix)]
    #[test]
    fn pathspec_like_file_name_is_compared_literally() {
        let name = ":(exclude,glob)**";
        let (r, old, new) = rebase_case(
            "pathspec",
            |r| r.write(name, "one\n"),
            |r| r.write("third.txt", "t\n"),
            |r| r.write(name, "two\n"),
        );
        assert!(!same_pr_diff(
            &r.0,
            &r.git(&["rev-parse", "main"]),
            &old,
            &new
        ));
    }
}
