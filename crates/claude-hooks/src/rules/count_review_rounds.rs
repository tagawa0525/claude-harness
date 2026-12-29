//! count-review-rounds: ローカルの /code-review のラウンドをブランチごとに数え、何ラウンド目かをモデルに伝える（ラウンドの数では止めない）。
//! 既定ブランチから遅れたブランチのレビューは、数える前に止めて、先に rebase させる
//!
//! 1 ラウンド目の後にもう 1 ラウンド行うかは、修正の大きさと危険からモデルが決める（/git-merge の「直す指摘の基準」）。数えるのは
//! 決定的なので hook が行い、判断の材料としてラウンドの数を渡す。ラウンドの数で止めないのは、確かめた誤りの修正まで数で止めると、
//! 修正が誰にも読まれずに残るか、別の名前のブランチに移す回り道を誘うため。
//!
//! - 数える呼び出し: Skill の `code-review` だけ。対象は引数の中で最初にある、ディレクトリとして在る絶対パス（無ければ
//!   hook の cwd）で、その worktree がチェックアウトしているブランチを数える。親が Agent でサブエージェントにレビューを依頼する
//!   ラウンドも、サブエージェントが呼ぶ Skill で数える。Agent の prompt は見ない（自然文から「/code-review を頼む」を見分ける判定は、
//!   否定や別のスキルを呼ぶ文に当たるか、依頼する文を落とした）
//! - 保存先: リポジトリの共通の git ディレクトリの `claude-review-rounds/<ブランチ名>`（`/` は `%2F`）。1 行が 1 ラウンドで、
//!   回したときの HEAD と時刻と、呼んだセッションの ID と、回した worktree を書く。worktree を消して作り直しても、rebase で HEAD が変わっても数は残る。ブランチの
//!   reflog の最も古い時刻より前の行は、消した前の同じ名前のブランチのものとして数えない（ブランチを消すと reflog も
//!   消え、作り直すと新しく始まる。rebase では続く。マージの前に rebase した HEAD は既定ブランチの祖先にならないので、
//!   祖先かでは見分けられない）
//! - 遅れ: マージの hook（pre-merge-check）は、遅れた head を拒否する。レビューの後に rebase すると head が変わり、レビューの記録が
//!   使えずにもう 1 ラウンド要るので、origin を fetch して遅れを数え、あれば止める。止めた回を行に書くと、record-local-review が
//!   その head でレビューしたと読むので、別のルールに分けず、行を書く前に見る。rebase の先が既定ブランチでないか、自分の
//!   ブランチでないもの（`gh-merge-base` のあるブランチ、fork、HEAD の作者が別の人、引数が PR を指す呼び出し）と、fetch できない
//!   ときは見ない
//! - 呼び出しの結果は見ないので、対象を見つけられなかった回とエラーの回も数える

use super::Rule;
use crate::git;
use crate::input::Input;
use crate::output::{Finding, notice};
use crate::shell::Shell;
use std::path::{Path, PathBuf};

pub struct CountReviewRounds;

/// 数を置く、共通の git ディレクトリの下のディレクトリ
const STATE_DIR: &str = "claude-review-rounds";

/// 引数の中のパスを切る字（空白、囲みの `` ` ``、引用符、括弧、和文の句読点）。record-local-review が /code-review の依頼文の
/// 対象を同じ字で切り、ラウンドの行の worktree と比べる
pub(crate) fn is_word_stop(c: char) -> bool {
    c.is_whitespace() || "`'\"「」（）()。、,;".contains(c)
}

/// 文字列の中で最初の、ディレクトリとして在る絶対パス（[`is_word_stop`] で切る）
fn first_directory(text: &str) -> Option<PathBuf> {
    text.split(is_word_stop)
        .map(|w| PathBuf::from(crate::shell::native(w).as_ref()))
        .filter(|p| p.is_absolute())
        .find(|p| p.is_dir())
}

/// ブランチ名をファイル名にする（`%` と `/` を符号にする）
pub(crate) fn branch_file_name(branch: &str) -> String {
    branch.replace('%', "%25").replace('/', "%2F")
}

/// ブランチの reflog の最も古い記録の時刻（UNIX 秒）。reflog が無ければ None
fn branch_created(dir: &Path, branch: &str) -> Option<u64> {
    let refname = format!("refs/heads/{branch}");
    let out = git::git(
        dir,
        &["reflog", "show", "--date=unix", "--format=%gd", &refname],
    )?;
    // 行は `refs/heads/<branch>@{<UNIX 秒>}`。最後の行が最も古い
    let last = out.lines().last()?;
    last.rsplit_once("@{")?.1.strip_suffix('}')?.parse().ok()
}

/// 数の保存先の行のうち、今のブランチのもの（ブランチの reflog の最も古い時刻より前の行は、消した前の同じ名前の
/// ブランチのものとして除く。reflog が無ければ全部を数える）
fn live_rounds(dir: &Path, branch: &str, path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let created = branch_created(dir, branch);
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| {
            let at: Option<u64> = l.split_whitespace().nth(1).and_then(|t| t.parse().ok());
            match (created, at) {
                (Some(c), Some(t)) => t >= c,
                _ => true,
            }
        })
        .map(str::to_string)
        .collect()
}

/// dir の clone の、ラウンドの数の保存先（共通の git ディレクトリの下。worktree をまたいで 1 つ）。dir が git のリポジトリの
/// 中でなければ None
fn state_dir(dir: &Path) -> Option<PathBuf> {
    // リポジトリを指す GIT_* を継承しない（git の hook の中や、そこから起動したセッションでは GIT_DIR が渡り、dir の
    // clone でなくそのリポジトリを引く）。探す範囲を止める GIT_CEILING_DIRECTORIES などは残す
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let common = String::from_utf8_lossy(&out.stdout);
    let common = common.trim_end_matches('\n');
    (out.status.success() && !common.is_empty()).then(|| Path::new(common).join(STATE_DIR))
}

/// 保存先の 1 行（1 ラウンド）。`at` は呼んだときの UNIX 秒、`session` は呼んだ Claude Code のセッションの ID、`dir` は回した
/// worktree（どちらも、書く前のバージョンの行と、ID の無い入力では None）
pub(crate) struct Round {
    pub(crate) head: String,
    pub(crate) at: Option<u64>,
    pub(crate) session: Option<String>,
    pub(crate) dir: Option<PathBuf>,
}

/// 保存先の 1 つのファイル（ブランチ）の名前と行
pub(crate) type BranchRounds = (String, Vec<Round>);

/// dir の clone の、ラウンドの数の保存先と、ファイルの名前（[`branch_file_name`]）ごとの行（書いた順）。dir が git のリポジトリの
/// 中でなければ None
pub(crate) fn rounds(dir: &Path) -> Option<(PathBuf, Vec<BranchRounds>)> {
    let state_dir = state_dir(dir)?;
    let files = std::fs::read_dir(&state_dir)
        .map(|files| {
            files
                .flatten()
                .filter_map(|file| {
                    let name = file.file_name().to_string_lossy().into_owned();
                    Some((name, std::fs::read_to_string(file.path()).ok()?))
                })
                .map(|(name, text)| {
                    let lines = text
                        .lines()
                        .filter_map(|l| {
                            // worktree は空白を含みうるので、最後の欄として行の残りを取る
                            let mut fields = l.splitn(4, ' ');
                            Some(Round {
                                head: fields.next()?.to_string(),
                                at: fields.next().and_then(|t| t.parse().ok()),
                                session: fields
                                    .next()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                dir: fields.next().filter(|d| !d.is_empty()).map(PathBuf::from),
                            })
                        })
                        .collect();
                    (name, lines)
                })
                .collect()
        })
        .unwrap_or_default();
    Some((state_dir, files))
}

/// dir の clone の、ラウンドの数の保存先と、そこに head を HEAD にして /code-review を呼んだ行があるか。ブランチは問わない
/// （同じ SHA なら同じコミット。ブランチの名前を変えても引ける）。dir が git のリポジトリの中でなければ None。
/// 行があるのは呼んだことで、レビューが対象を読めたことまでは示さない（[`CountReviewRounds`] は結果を見ない）
pub(crate) fn round_ran_at(dir: &Path, head: &str) -> Option<(PathBuf, bool)> {
    let (state_dir, files) = rounds(dir)?;
    let found = files.iter().flat_map(|(_, f)| f).any(|r| r.head == head);
    Some((state_dir, found))
}

/// 引数が、worktree でなく PR（URL か番号）を指すか
fn names_pull_request(args: &str) -> bool {
    args.split(is_word_stop).any(|word| {
        let number = word.strip_prefix('#').unwrap_or(word);
        word.contains("/pull/")
            || (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// 自分のブランチが GitHub の origin の既定ブランチから遅れていれば、既定ブランチと遅れのコミットの数
fn behind(dir: &Path, branch: &str) -> Option<(String, u64)> {
    if !git::has_github_remote(dir) || git::is_fork(dir) {
        return None;
    }
    let base = git::default_branch(dir).filter(|b| b.starts_with("origin/"))?;
    let name = git::local_name(&base);
    let stacked_on = git::git(
        dir,
        &["config", "--get", &format!("branch.{branch}.gh-merge-base")],
    );
    if branch == name || stacked_on.is_some_and(|b| b != name) {
        return None;
    }
    let author = git::git(dir, &["log", "-1", "--format=%ae", "HEAD"]);
    let me = git::git(dir, &["config", "--get", "user.email"]);
    if me.is_some() && me != author {
        return None;
    }
    git::git(dir, &["fetch", "-q", "origin"])?;
    let count = git::git(dir, &["rev-list", "--count", &format!("HEAD..{base}")])?;
    let count: u64 = count.trim().parse().ok()?;
    (count > 0).then_some((base, count))
}

fn stale(dir: &Path, branch: &str, base: &str, count: u64) -> String {
    let dir = dir.display();
    format!(
        "ブランチ {branch} は {base} より {count} コミット遅れています。/code-review の前に rebase してください。\
         マージの hook は遅れたブランチを拒否し、レビューの後に rebase すると、head が変わってレビューをやり直すことになります。\n\
         手順: 変更をコミットしてから、\n\
         1. git -C \"{dir}\" rebase {base}\n\
         2. その worktree で ~/.claude/skills/language-checks/scripts/run-checks.sh --base {base}\n\
         3. push 済みなら git -C \"{dir}\" push --force-with-lease\n\
         4. 同じ引数で /code-review を呼び直す\n\
         ほかのブランチの上に積んだブランチなら、rebase せずに土台を記録すると、この検査の対象から外れます: \
         git -C \"{dir}\" config branch.{branch}.gh-merge-base <土台のブランチ>"
    )
}

fn context(branch: &str, round: usize) -> String {
    format!(
        "ブランチ {branch} のローカルの /code-review の {round} ラウンド目です（サブエージェントと親のラウンドの合計。rebase の後のラウンドも数えます）。\
         ラウンドの数では止めません。直した後にもう 1 ラウンド行うかは、修正の大きさと危険で決めます（/git-merge の「直す指摘の基準」の「終わり」の項）。"
    )
}

impl Rule for CountReviewRounds {
    fn name(&self) -> &'static str {
        "count-review-rounds"
    }

    fn tools(&self) -> &'static [&'static str] {
        &["Skill"]
    }

    fn check(&self, input: &Input, _shell: &Shell) -> Vec<Finding> {
        if input.tool_name != "Skill" || input.skill != "code-review" {
            return Vec::new();
        }
        // 対象を書かない /code-review は cwd の差分を見る
        let named = first_directory(&input.args);
        let is_pull_request = named.is_none() && names_pull_request(&input.args);
        let dir = named.unwrap_or_else(|| input.cwd.clone());
        let branch = git::current_branch(&dir);
        if branch.is_empty() {
            return Vec::new();
        }
        let Some(state_dir) = state_dir(&dir) else {
            return Vec::new();
        };
        if !is_pull_request && let Some((base, count)) = behind(&dir, &branch) {
            return vec![Finding::Deny(stale(&dir, &branch, &base, count))];
        }
        let path = state_dir.join(branch_file_name(&branch));
        let mut lines = live_rounds(&dir, &branch, &path);
        let head = git::git(&dir, &["rev-parse", "HEAD"]).unwrap_or_default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // セッションは、record-local-review が 0 件の記録の前に、このラウンドの /code-review の記録（サブエージェントの
        // transcript）を探すのに使う。空白を含む値は行の区切りを崩すので書かない
        let session = &input.session_id;
        if session.is_empty() || session.contains(char::is_whitespace) {
            lines.push(format!("{head} {now}"));
        } else {
            lines.push(format!("{head} {now} {session} {}", dir.display()));
        }
        let written = std::fs::create_dir_all(&state_dir)
            .and_then(|()| std::fs::write(&path, lines.join("\n") + "\n"));
        if let Err(e) = written {
            notice(format!(
                "count-review-rounds: {} にラウンドの数を書けません: {e}",
                path.display()
            ));
            return Vec::new();
        }
        vec![Finding::Context(context(&branch, lines.len()))]
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::TempDir;
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        // CI の runner のように、グローバルの設定に名前とメールが無い所でもコミットできるようにする
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-q", "-m", file]);
    }

    /// main に 1 コミット、`branch` に 1 コミットのリポジトリ（`branch` をチェックアウトしたまま）
    struct Repo {
        _tmp: TempDir,
        dir: PathBuf,
    }

    fn repo(branch: &str) -> Repo {
        let tmp = TempDir::new("repo");
        let dir = tmp.0.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        // 手元のグローバルの hook（コミットの件名の検査）を使わない
        git(&dir, &["config", "core.hooksPath", "/nonexistent/hooks"]);
        commit(&dir, "init");
        git(&dir, &["switch", "-q", "-c", branch]);
        commit(&dir, "x");
        Repo { dir, _tmp: tmp }
    }

    fn skill(name: &str, args: &str, cwd: &Path) -> Input {
        let json = serde_json::json!({
            "tool_name": "Skill",
            "tool_input": {"skill": name, "args": args},
            "cwd": cwd,
        });
        Input::parse(&json.to_string()).unwrap()
    }

    fn agent(prompt: &str, cwd: &Path) -> Input {
        let json = serde_json::json!({
            "tool_name": "Agent",
            "tool_input": {"prompt": prompt, "description": "d"},
            "cwd": cwd,
        });
        Input::parse(&json.to_string()).unwrap()
    }

    fn review(r: &Repo) -> Input {
        skill(
            "code-review",
            &format!("high {}", r.dir.display()),
            Path::new("/"),
        )
    }

    fn run(input: &Input) -> Vec<Finding> {
        CountReviewRounds.check(input, &Shell::parse(""))
    }

    /// ラウンドを回し、hook が伝えた文（止めたら panic）
    fn round(input: &Input) -> String {
        let mut context = None;
        for f in run(input) {
            match f {
                Finding::Deny(s) => panic!("ラウンドの数では止めないはず: {s}"),
                Finding::Context(s) => context = Some(s),
                Finding::Prepend { .. } => panic!("ラウンドの数ではコマンドを書き換えないはず"),
            }
        }
        context.expect("ラウンドの数を伝えるはず")
    }

    #[test]
    fn rounds_are_never_denied_and_each_tells_its_number() {
        let r = repo("feat/x");
        for n in 1..=9 {
            let context = round(&review(&r));
            assert!(context.contains(&format!("{n} ラウンド目")), "{context}");
            assert!(context.contains("feat/x"), "{context}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_drive_path_names_the_review_target() {
        let r = repo("feat/msys");
        let args = format!("high {}", crate::shell::to_msys(&r.dir));
        let context = round(&skill("code-review", &args, Path::new(r"C:\")));
        assert!(context.contains("feat/msys"), "{context}");
    }

    #[test]
    fn the_line_names_the_session_that_ran_the_round() {
        // record-local-review は、0 件の記録の前に、このセッションの /code-review の記録（サブエージェントの transcript）を
        // 探して差分を読んだかを確かめる
        let r = repo("feat/s");
        let mut input = review(&r);
        input.session_id = "0a87f718-session".into();
        round(&input);
        let head = git_out(&r.dir, &["rev-parse", "HEAD"]);
        let (_, files) = rounds(&r.dir).expect("clone の中");
        let lines: Vec<&Round> = files.iter().flat_map(|(_, f)| f).collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].head, head);
        assert_eq!(lines[0].session.as_deref(), Some("0a87f718-session"));
        // 回した worktree（空白を含んでもよい）。record-local-review が、同じ頃に回したほかの worktree のラウンドと分ける
        assert_eq!(lines[0].dir.as_deref(), Some(r.dir.as_path()));
        // 前のバージョンの hook が書いた、セッションの無い行も読む
        let state = state_dir(&r.dir).unwrap();
        std::fs::write(state.join("old"), format!("{head} 1794900000\n")).unwrap();
        let (_, files) = rounds(&r.dir).unwrap();
        let old: Vec<&Round> = files
            .iter()
            .flat_map(|(_, f)| f)
            .filter(|l| l.session.is_none())
            .collect();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].at, Some(1794900000));
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn agent_is_not_counted() {
        let r = repo("docs/y");
        let wt = r.dir.display();
        let prompts = [
            format!("/code-review を Skill で呼び、次の引数で回す: `high {wt}`。"),
            format!("`/code-review high {wt}` を Skill で呼ぶ。"),
        ];
        for prompt in &prompts {
            assert!(
                run(&agent(prompt, Path::new("/"))).is_empty(),
                "数えないはず: {prompt}"
            );
        }
        assert!(round(&review(&r)).contains("1 ラウンド目"));
    }

    #[test]
    fn other_skills_are_not_counted() {
        let r = repo("docs/y");
        let simplify = skill("simplify", &r.dir.display().to_string(), Path::new("/"));
        for _ in 0..3 {
            assert!(run(&simplify).is_empty());
        }
        assert!(round(&review(&r)).contains("1 ラウンド目"));
    }

    #[test]
    fn review_without_a_path_counts_the_branch_of_cwd() {
        let r = repo("docs/y");
        round(&skill("code-review", "high", &r.dir));
        assert!(round(&review(&r)).contains("2 ラウンド目"));
    }

    #[test]
    fn path_in_backquotes_and_followed_by_punctuation_is_found() {
        let r = repo("docs/y");
        round(&skill(
            "code-review",
            &format!("high `{}`。焦点: a", r.dir.display()),
            Path::new("/"),
        ));
        assert!(round(&review(&r)).contains("2 ラウンド目"));
    }

    #[test]
    fn branches_are_counted_separately() {
        let r = repo("docs/y");
        round(&review(&r));
        round(&review(&r));
        let other = r.dir.with_file_name("other");
        git(
            &r.dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "docs/z",
                other.to_str().unwrap(),
                "main",
            ],
        );
        commit(&other, "z");
        let input = skill(
            "code-review",
            &format!("high {}", other.display()),
            Path::new("/"),
        );
        let context = round(&input);
        assert!(context.contains("1 ラウンド目"), "{context}");
        assert!(context.contains("docs/z"), "{context}");
    }

    #[test]
    fn count_survives_a_rebase_of_the_branch() {
        let r = repo("docs/y");
        round(&review(&r));
        git(&r.dir, &["switch", "-q", "main"]);
        commit(&r.dir, "on-main");
        git(&r.dir, &["switch", "-q", "docs/y"]);
        git(&r.dir, &["rebase", "-q", "main"]);
        assert!(round(&review(&r)).contains("2 ラウンド目"));
    }

    #[test]
    fn rounds_of_a_merged_branch_do_not_count_for_a_new_branch_of_the_same_name() {
        let r = repo("docs/y");
        round(&review(&r));
        git(&r.dir, &["switch", "-q", "main"]);
        git(&r.dir, &["merge", "-q", "--no-ff", "-m", "merge", "docs/y"]);
        git(&r.dir, &["branch", "-q", "-D", "docs/y"]);
        // 同じ秒の中で作り直すと、ブランチの作成の時刻と前の行の時刻を見分けられない
        std::thread::sleep(std::time::Duration::from_millis(1100));
        git(&r.dir, &["switch", "-q", "-c", "docs/y"]);
        commit(&r.dir, "again");
        assert!(round(&review(&r)).contains("1 ラウンド目"));
    }

    #[test]
    fn rounds_before_a_rebase_of_a_merged_branch_do_not_count_for_a_new_branch_of_the_same_name() {
        let r = repo("docs/y");
        round(&review(&r));
        git(&r.dir, &["switch", "-q", "main"]);
        commit(&r.dir, "on-main");
        git(&r.dir, &["switch", "-q", "docs/y"]);
        git(&r.dir, &["rebase", "-q", "main"]);
        git(&r.dir, &["switch", "-q", "main"]);
        git(&r.dir, &["merge", "-q", "--no-ff", "-m", "merge", "docs/y"]);
        git(&r.dir, &["branch", "-q", "-D", "docs/y"]);
        // 同じ秒の中で作り直すと、ブランチの作成の時刻と前の行の時刻を見分けられない
        std::thread::sleep(std::time::Duration::from_millis(1100));
        git(&r.dir, &["switch", "-q", "-c", "docs/y"]);
        commit(&r.dir, "again");
        assert!(round(&review(&r)).contains("1 ラウンド目"));
    }

    #[test]
    fn detached_head_is_not_counted() {
        let r = repo("docs/y");
        git(&r.dir, &["switch", "-q", "--detach"]);
        for _ in 0..3 {
            assert!(run(&review(&r)).is_empty());
        }
    }

    /// origin の main が `commits` 進んだ、GitHub のリモートのあるリポジトリ（origin はローカルの bare）
    fn repo_behind(branch: &str, commits: usize) -> Repo {
        let r = repo(branch);
        let origin = r.dir.with_file_name("origin.git");
        let origin = origin.to_str().unwrap();
        git(&r.dir, &["init", "-q", "--bare", "-b", "main", origin]);
        git(&r.dir, &["remote", "add", "origin", origin]);
        git(&r.dir, &["remote", "add", "gh", "https://github.com/o/r"]);
        git(&r.dir, &["config", "user.email", "t@example.com"]);
        git(&r.dir, &["push", "-q", "origin", "main"]);
        git(&r.dir, &["fetch", "-q", "origin"]);
        // ほかのセッションのマージのように、手元の追跡ブランチを変えずに origin だけを進める
        let other = r.dir.with_file_name("other-clone");
        git(&r.dir, &["clone", "-q", origin, other.to_str().unwrap()]);
        git(&other, &["config", "core.hooksPath", "/nonexistent/hooks"]);
        for n in 0..commits {
            commit(&other, &format!("on-main-{n}"));
        }
        git(&other, &["push", "-q", "origin", "main"]);
        r
    }

    fn denial(input: &Input) -> Option<String> {
        run(input).into_iter().find_map(|f| match f {
            Finding::Deny(s) => Some(s),
            _ => None,
        })
    }

    #[test]
    fn a_branch_behind_the_default_branch_is_denied_until_rebased() {
        let r = repo_behind("feat/x", 2);
        let text = denial(&review(&r)).expect("遅れていれば止めるはず");
        for part in [
            "feat/x",
            "origin/main より 2 コミット",
            "rebase origin/main",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // 止めた回は、レビューしたと読まれないよう、数えない
        let (_, files) = rounds(&r.dir).unwrap();
        assert!(files.is_empty());
        git(&r.dir, &["rebase", "-q", "origin/main"]);
        assert!(round(&review(&r)).contains("1 ラウンド目"));
    }

    #[test]
    fn a_branch_that_is_not_mine_or_not_on_the_default_branch_is_not_checked() {
        let stacked = repo_behind("feat/top", 1);
        let key = "branch.feat/top.gh-merge-base";
        git(&stacked.dir, &["config", key, "feat/base"]);
        round(&review(&stacked));

        let other = repo_behind("feat/theirs", 1);
        git(&other.dir, &["config", "user.email", "me@example.com"]);
        round(&review(&other));

        let fork = repo_behind("feat/fork", 1);
        let url = "https://github.com/up/r";
        git(&fork.dir, &["remote", "add", "upstream", url]);
        round(&review(&fork));
    }

    #[test]
    fn a_review_of_a_pull_request_does_not_check_the_branch_of_cwd() {
        let r = repo_behind("feat/x", 1);
        for args in ["high 12", "high #12", "high https://github.com/o/r/pull/12"] {
            round(&skill("code-review", args, &r.dir));
        }
        assert!(denial(&skill("code-review", "high", &r.dir)).is_some());
    }

    #[test]
    fn a_failed_fetch_does_not_stop_the_review() {
        let r = repo_behind("feat/x", 1);
        git(
            &r.dir,
            &["remote", "set-url", "origin", "/nonexistent/r.git"],
        );
        round(&review(&r));
    }
}
