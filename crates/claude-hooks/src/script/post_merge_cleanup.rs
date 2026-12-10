//! `post-merge-cleanup.sh <branch>`: PR のマージの後（または /git-merge の後）に、ブランチと worktree を片付ける。
//! 順は gh-pr-merge のスキルの「クリーンアップ」と、`claude/scripts/post-merge-cleanup.sh` の説明に書く:
//!
//! - （0 の前）cwd のリポジトリに branch の痕跡（ローカルのブランチ、リモート追跡の ref、リモートのブランチ、そのブランチを
//!   head とするマージ済みの PR（段階 5 の head と同じく、push 先の GitHub のリポジトリと gh の既定のリポジトリで探す））が
//!   無ければ、何も変えずに止める。確かめられないときも止める
//! - 段階 0: ローカルの branch の先端が既定のブランチ（無ければ、追うリモートの既定のブランチを fetch したもの）の祖先で
//!   なければ、何も消さずに止める。第 2 引数（マージの前の既定のブランチ。/git-merge が渡す）を受けたら、その後の
//!   既定のブランチの第 1 親の列に、branch の先端を 2 番目以降の親に持つマージコミットが無ければ、何も消さずに止める
//! - 段階 1: branch をチェックアウトしている worktree を消す（既定のブランチの worktree に移ってから）。メインの worktree
//!   なら消さずに、段階 2 で既定のブランチへ切り替える（未コミットの変更があるか、既定のブランチが別の worktree にあれば、
//!   何も変えずに止まる）。既定のブランチがどの worktree にも無く、メインの worktree が branch でないブランチか
//!   detached HEAD なら、どの worktree も切り替えず、段階 2 は refs/heads/<既定のブランチ> を fetch . で進める
//! - 段階 2: 既定のブランチへ切り替え、fetch --prune、追跡ブランチへ merge --ff-only（既定のブランチの上流がリモートの追跡ブランチでなければ省き、上流が無く origin があれば NOTE）。配置するものが変われば NOTE（差の起点は第 2 引数か、pull の前の HEAD）
//! - 段階 3: origin から予約のタグを取り、既定のブランチの履歴に記録が入った番号のタグを消す（design-records prune）
//! - 段階 4: ローカルのブランチを消す（-d。メインの worktree を切り替えなかったときは、既定のブランチに入っていることを確かめ
//!   直して -D。-d は上流の無いブランチを、既定のブランチでない HEAD と比べて拒む）
//! - 段階 5: リモートのブランチを消す（ls-remote の今の先端で比べ、リモートの既定のブランチが先端を含まないとき、手元の既定のブランチに
//!   無いコミットがあるとき、リモートの既定のブランチが手元に無いとき、リモートを読めないときと、open の PR の head か base のときは残す。
//!   PR は push 先の GitHub のリポジトリで探し、head は gh の既定のリポジトリでも探す）
//!
//! git と gh の失敗のうち、続けられないものは、その標準エラーを出したまま、その終了コードで終える

use std::path::PathBuf;
use std::process::{Command, Output};

use crate::shell::sh_word;

const USAGE: &str = "Usage: post-merge-cleanup.sh <branch> [<マージの前の既定のブランチ>]";

/// git を起動して出力を受ける（起動できなければ None）
fn run(args: &[&str]) -> Option<Output> {
    Command::new("git").args(args).output().ok()
}

/// git が成功したら、標準出力（末尾の改行を除く）
fn git(args: &[&str]) -> Option<String> {
    run(args).filter(|o| o.status.success()).map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .trim_end_matches('\n')
            .to_string()
    })
}

fn ok(args: &[&str]) -> bool {
    run(args).is_some_and(|o| o.status.success())
}

/// git を標準入出力を引き継いで起動し、失敗すればその終了コード（sh の set -e と同じく、そこで止める）
fn step(args: &[&str]) -> Result<(), i32> {
    match Command::new("git").args(args).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(crate::child::exit_code(s)),
        Err(e) => {
            eprintln!("ERROR: git を起動できません: {e}");
            Err(1)
        }
    }
}

fn worktree_of(list: &str, branch: &str) -> Option<String> {
    let want = format!("refs/heads/{branch}");
    let mut path = None;
    let mut found = None;
    for line in list.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(p.to_string());
        } else if line.strip_prefix("branch ") == Some(want.as_str()) {
            found = path.clone();
        }
    }
    found
}

/// PATH で name を探したパス（Windows は PATHEXT の .cmd なども探す。起動はしない。--version などに答えない偽物もある）
fn tool(name: &str) -> Option<PathBuf> {
    crate::staged_checks::find_on_path(name)
}

fn gh_available() -> bool {
    tool("gh").is_some()
}

/// 見つけたパスの gh（Command は拡張子の無い名前に .exe しか追加しない）
fn gh() -> Command {
    Command::new(tool("gh").unwrap_or_else(|| PathBuf::from("gh")))
}

pub fn main(args: &[String]) -> i32 {
    let (branch, base) = match args {
        [branch] => (branch, None),
        [branch, base] if !base.is_empty() => (branch, Some(base.as_str())),
        _ => {
            eprintln!("{USAGE}");
            return 1;
        }
    };
    if branch.is_empty() {
        eprintln!("{USAGE}");
        return 1;
    }
    match cleanup(branch, base) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn cleanup(branch: &str, base: Option<&str>) -> Result<(), i32> {
    if git(&["rev-parse", "--git-dir"]).is_none() {
        eprintln!("ERROR: git リポジトリではありません");
        return Err(1);
    }
    let Some(default) = ["main", "master"].into_iter().find(|b| {
        ok(&[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{b}"),
        ])
    }) else {
        eprintln!("ERROR: 既定ブランチ（main / master）が見つかりません");
        return Err(1);
    };
    if branch == default {
        eprintln!("ERROR: 既定ブランチ {default} は削除しません");
        return Err(1);
    }
    // 何も変える前に、渡されたマージの前の既定のブランチを確かめる（NOTE の差の起点になる）
    let before = match base {
        None => None,
        Some(rev) => {
            let Some(commit) = git(&["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")])
            else {
                eprintln!(
                    "ERROR: マージの前の既定のブランチ {rev} がコミットとして解決できません。何も変えていません"
                );
                return Err(1);
            };
            if !ok(&[
                "merge-base",
                "--is-ancestor",
                &commit,
                &format!("refs/heads/{default}"),
            ]) {
                eprintln!(
                    "ERROR: {rev} は {default} の祖先ではありません（マージの前の {default} を渡す）。何も変えていません"
                );
                return Err(1);
            }
            Some(commit)
        }
    };
    // リモートの名前はブランチを消す前に読む（branch -d で設定も消える）
    let remote = git(&["config", &format!("branch.{branch}.remote")])
        .unwrap_or_else(|| "origin".to_string());

    // --- 1. worktree の場所 ---
    let list = git(&["worktree", "list", "--porcelain"]).unwrap_or_default();
    let main_root = list
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("worktree "))
        .unwrap_or("")
        .to_string();
    // メインの worktree でチェックアウトしているブランチ（worktree を作らずに作業した）は、メインの worktree を消さずに、
    // 段階 2 で既定のブランチへ切り替える
    let branch_wt = worktree_of(&list, branch);
    let in_main = branch_wt.as_deref() == Some(main_root.as_str());
    let wt_path = branch_wt.filter(|_| !in_main);
    let default_root = worktree_of(&list, default);
    // 以降は既定のブランチの worktree（どこにもチェックアウトされていなければメインの worktree）で行う。今いる
    // worktree が対象のものでも、無関係なブランチのものでも、そこでは既定のブランチへ switch できない
    let base = PathBuf::from(default_root.clone().unwrap_or_else(|| main_root.clone()));
    if let Err(e) = std::env::set_current_dir(&base) {
        eprintln!("ERROR: {} に移れません: {e}", base.display());
        return Err(1);
    }

    // 手元だけで決まる確認を、ネットワークに行く痕跡とマージ済みかの確認（fetch する）より先にする
    if in_main {
        main_worktree_can_switch(branch, default, &main_root, default_root.as_deref())?;
    }
    trace(branch, &remote, &main_root)?;
    merged(branch, default, default_root.as_deref())?;
    if let Some(before) = &before {
        merge_commit_of(branch, default, before)?;
    }

    match &wt_path {
        Some(wt) => {
            step(&["worktree", "remove", wt])?;
            println!("WORKTREE_REMOVED: {wt}");
        }
        None => println!("WORKTREE_REMOVED: none"),
    }

    // 既定のブランチがどの worktree にも無いとき、メインの worktree が branch でないブランチ（ほかのセッションの作業中の
    // もの）か detached HEAD を取り出していれば、そこで既定のブランチへ switch するとその作業を置き去りにしてしまう。
    // そのときは worktree を切り替えず、ref だけを進める（一時の worktree に取り出す案を捨てた理由は #453 のコメント）
    let checkout = default_root.is_some() || in_main;
    let sync_root = if checkout {
        Ok(base.to_string_lossy().into_owned())
    } else {
        Err(main_root.as_str())
    };
    update_default(default, before.as_deref(), sync_root)?;
    reservations()?;

    if ok(&[
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ]) {
        if checkout {
            step(&["branch", "-d", "-q", branch])?;
        } else {
            // -d は、上流の無いブランチを HEAD（メインの worktree の別のブランチ）に入っているかで見て拒む。既定の
            // ブランチに入っていることを確かめ直してから -D で消す（段階 0 の後に先端が動いていれば止める）
            if !ok(&[
                "merge-base",
                "--is-ancestor",
                &format!("refs/heads/{branch}"),
                &format!("refs/heads/{default}"),
            ]) {
                eprintln!(
                    "ERROR: {branch} は {default} にまだマージされていません（段階 0 の後に先端が動いた）。ローカルのブランチは残っています"
                );
                return Err(1);
            }
            step(&["branch", "-D", "-q", branch])?;
        }
        println!("LOCAL_BRANCH: deleted");
    } else {
        println!("LOCAL_BRANCH: none");
    }

    remote_branch(branch, &remote, default)
}

/// メインの worktree でチェックアウトしているブランチは、段階 2 で
/// メインの worktree を既定のブランチへ切り替えて、そのブランチのチェックアウトを解く。
/// 未コミットの変更があると既定のブランチへ持ち込むので、linked worktree の remove と同じく止める。既定のブランチが別の
/// worktree にあると切り替えられず、後の branch -d で止まるので、先に止めて解き方を示す（どちらも何も変えない）。
/// 1 つ目で返すと、それを直して再実行した後に 2 つ目を知るので、両方を見てから止める
fn main_worktree_can_switch(
    branch: &str,
    default: &str,
    main_root: &str,
    default_root: Option<&str>,
) -> Result<(), i32> {
    let mut stop = false;
    let status = run(&["-C", main_root, "status", "--porcelain"]);
    match status.as_ref().filter(|o| o.status.success()) {
        Some(o) if o.stdout.is_empty() => {}
        Some(_) => {
            stop = true;
            eprintln!(
                "ERROR: {branch} をチェックアウトしているメインの worktree（{main_root}）に未コミットの変更があります。何も変えていません"
            );
            eprintln!(
                "  修正方法: 残す変更は、cd {} && ~/.claude/scripts/worktree-add.sh <新しいブランチ> --from {} --carry-changes で別の worktree へ移し、要らない変更は捨ててから、もう一度実行する。起点を {branch} にするのは、変更がその上で書かれていて、{default} はローカルとリモートのどちらがマージを含むかが流れで違うため（{branch} は {default} に入っているので、新しいブランチの差分は移した変更だけになる）。stash は全 worktree で共有され、hook が止めるので使わない。マージ済みの {branch} にコミットすると、マージしていないブランチになって次の実行が止まる",
                sh_word(main_root),
                sh_word(branch)
            );
        }
        None => {
            stop = true;
            let why = match &status {
                Some(o) => match String::from_utf8_lossy(&o.stderr).trim() {
                    "" => o.status.to_string(),
                    err => err.replace('\n', " "),
                },
                None => "git を起動できない".to_string(),
            };
            eprintln!(
                "ERROR: {branch} をチェックアウトしているメインの worktree（{main_root}）で git status が失敗し、切り替えてよい状態かを確かめられません（{why}）。何も変えていません"
            );
            eprintln!(
                "  修正方法: git -C {} status で原因を確かめて直してから、もう一度実行する",
                sh_word(main_root)
            );
        }
    }
    if let Some(other) = default_root {
        // 変更を残したまま切り替えると、次の実行は in_main でなくなってこの検査を通らず、変更を確かめずにブランチを消す
        let first = if stop {
            "上の ERROR を先に直してから（変更を残したまま切り替えると、次の実行はメインの worktree を確かめずにブランチを消す）、"
        } else {
            ""
        };
        stop = true;
        eprintln!(
            "ERROR: {branch} はメインの worktree（{main_root}）でチェックアウトされ、{default} は別の worktree（{other}）にあるので、メインの worktree を {default} に切り替えられません。何も変えていません"
        );
        eprintln!(
            "  修正方法: {first}メインの worktree で別のブランチに切り替える（git -C {} switch --detach など）か、{other} を片付けてから、もう一度実行する",
            sh_word(main_root)
        );
    }
    if stop { Err(1) } else { Ok(()) }
}

/// 手元（ローカルのブランチ、リモート追跡の ref）を先に見て、無いときだけネットワークに行く
fn trace(branch: &str, remote: &str, main_root: &str) -> Result<(), i32> {
    let no_trace = |extra: &str| {
        eprintln!(
            "ERROR: {branch} の痕跡（ローカルのブランチ、worktree、リモート追跡の ref、リモートのブランチ{extra}）が {main_root} にありません。何も変えていません"
        );
        eprintln!(
            "  修正方法: そのブランチのリポジトリの中で実行する（別のリポジトリのブランチなら cd <そのリポジトリ> && post-merge-cleanup.sh {branch}）。ブランチ名を確かめる。このリポジトリで片付けを終えた後のやり直しなら、もう何もしなくてよい"
        );
        Err(1)
    };
    let cannot_check = |why: &str, fix: &str| {
        eprintln!("ERROR: {branch} の痕跡が {main_root} の手元に無く、{why}。何も変えていません");
        eprintln!(
            "  修正方法: {fix}。そのあと、もう一度実行する。別のリポジトリのブランチなら cd <そのリポジトリ> && post-merge-cleanup.sh {branch}"
        );
        Err(1)
    };
    // チェックアウトした worktree はローカルのブランチを持つので、ブランチの有無で数える。リモート追跡の ref は
    // リモートごとに見る（refs/remotes/*/<branch> の glob はブランチ名の / を跨がない）
    let mut found = ok(&[
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ]) || git(&["remote"]).unwrap_or_default().lines().any(|r| {
        ok(&[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{r}/{branch}"),
        ])
    });
    if !found && ok(&["remote", "get-url", remote]) {
        // 標準エラーは分けて受ける（成功しても警告を出すことがあり、混ぜると痕跡があると読み違える）
        let out = run(&[
            "ls-remote",
            "--heads",
            remote,
            &format!("refs/heads/{branch}"),
        ]);
        match out {
            Some(o) if o.status.success() => found = !o.stdout.is_empty(),
            other => {
                let err = other
                    .map(|o| String::from_utf8_lossy(&o.stderr).replace('\n', " "))
                    .unwrap_or_default();
                return cannot_check(
                    &format!("{remote} のブランチを確かめられない（git ls-remote が失敗: {err}）"),
                    &format!("{remote} に届かない原因（ネットワークや認証）を直す"),
                );
            }
        }
    }
    if found {
        return Ok(());
    }
    // マージ済みの PR は、段階 5 の head の確認と同じリポジトリ（push 先と gh の既定）で探す。gh pr list が失敗した
    // リポジトリは見つからなかったと数え、push 先の URL に GitHub のリポジトリと読めないものがあれば、読めた push 先も
    // 探さない（push_repos は最初の読めない URL で理由を返す）。どちらも見つからない側に倒れ、どこにも見つからなければ
    // 理由を添えて止まるので、確かめられないときに続けない
    let (repos, mut failed) = match push_repos(remote) {
        Ok(repos) => (repos, Vec::new()),
        Err(why) => (Vec::new(), vec![why]),
    };
    let in_default = gh_has_default();
    let searched = !repos.is_empty() || in_default;
    if !searched && failed.is_empty() {
        return no_trace("");
    }
    if searched && !gh_available() {
        return cannot_check(
            "マージ済みの PR を確かめられない（gh が無い）",
            "gh を PATH に置く",
        );
    }
    // gh pr list は新しい順に返す。名前だけで照らすので、別のリポジトリのブランチと同じ名前の古い PR でも通る。どの PR
    // を痕跡にしたかを NOTE で見せ、呼ぶ側が自分の PR かを読めるようにする
    let targets = repos
        .iter()
        .map(|r| Some(r.as_str()))
        .chain(in_default.then_some(None));
    let mut merged_pr = None;
    for repo in targets {
        match prs(repo, "--head", branch, "merged", "url") {
            Ok(urls) => {
                merged_pr = urls.into_iter().next();
                if merged_pr.is_some() {
                    break;
                }
            }
            Err(err) => failed.push(format!(
                "{} で gh pr list が失敗: {err}",
                repo.unwrap_or("gh の既定のリポジトリ")
            )),
        }
    }
    let Some(merged_pr) = merged_pr else {
        if failed.is_empty() {
            return no_trace("、マージ済みの PR");
        }
        return cannot_check(
            &format!("マージ済みの PR を確かめられない（{}）", failed.join("。")),
            "失敗の原因（ネットワーク、認証、リモートの URL）を直す",
        );
    };
    println!(
        "NOTE: {branch} は手元にもリモートにも無く、マージ済みの PR {merged_pr} を痕跡として片付けを続ける。自分の PR でなければ、別のリポジトリのブランチを渡している（cd <そのリポジトリ> && post-merge-cleanup.sh {branch}）"
    );
    Ok(())
}

/// 段階 0: マージ済みか。先端が既定のブランチの祖先か（squash や rebase のマージは、先端が履歴に残らないので未マージの扱い）。
/// gh pr merge の後はローカルの既定のブランチがまだ pull されていないので、追うリモートの既定のブランチも fetch して
/// 見る。refs/heads/ を付けるのは、同じ名前のタグが先に解決されて別のコミットで判定されるのを避けるため
fn merged(branch: &str, default: &str, default_root: Option<&str>) -> Result<(), i32> {
    let local = format!("refs/heads/{branch}");
    if !ok(&["show-ref", "--verify", "--quiet", &local])
        || ok(&[
            "merge-base",
            "--is-ancestor",
            &local,
            &format!("refs/heads/{default}"),
        ])
    {
        return Ok(());
    }
    // 失敗を上流が無いことにすると、上流でマージしたブランチを未マージと報告する
    let upstream = match run(&[
        "for-each-ref",
        "--format=%(upstream)",
        &format!("refs/heads/{default}"),
    ]) {
        Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim_end_matches('\n')
            .to_string(),
        other => {
            let why = other
                .map(|o| String::from_utf8_lossy(&o.stderr).trim().replace('\n', " "))
                .unwrap_or_default();
            eprintln!(
                "ERROR: {default} の上流を確かめられません（git for-each-ref が失敗: {why}）。何も消していません"
            );
            eprintln!(
                "  修正方法: git for-each-ref が失敗する原因（ref の破損など）を直して、もう一度実行する"
            );
            return Err(1);
        }
    };
    let mut fetch_error = String::new();
    if upstream.starts_with("refs/remotes/") {
        let up_remote = git(&["config", &format!("branch.{default}.remote")]).unwrap_or_default();
        match run(&["fetch", "-q", &up_remote]) {
            Some(o) if o.status.success() => {
                if ok(&["merge-base", "--is-ancestor", &local, &upstream]) {
                    return Ok(());
                }
            }
            other => {
                let out = other
                    .map(|o| {
                        let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                        s.push_str(&String::from_utf8_lossy(&o.stderr));
                        s.trim_end().replace('\n', " ")
                    })
                    .unwrap_or_default();
                fetch_error = format!("{up_remote} の fetch に失敗した（{out}）");
            }
        }
    }
    let short_up = upstream.strip_prefix("refs/remotes/").unwrap_or(&upstream);
    let mut detail = if short_up.is_empty() {
        format!("{default}の履歴にブランチの先端が無い")
    } else {
        format!("{default}、{short_up}の履歴にブランチの先端が無い")
    };
    if !fetch_error.is_empty() {
        detail.push_str(&format!(
            "。{fetch_error}。マージ済みでも、{short_up} を取れないと確かめられない"
        ));
    }
    let mut hint =
        "マージを終える（コンフリクトの解消や hook の拒否の原因を直して、もう一度マージする）"
            .to_string();
    if let Some(root) = default_root
        && ok(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
    {
        detail.push_str(&format!(
            "。{default} の worktree（{root}）に MERGE_HEAD が残っている（マージが途中で止まっている）"
        ));
        hint.push_str("。やり直すなら、途中のマージを git merge --abort で取り消してから直す");
    }
    if !fetch_error.is_empty() {
        hint = format!("fetch の失敗の原因（ネットワークや認証）を直す。{hint}");
    }
    eprintln!(
        "ERROR: {branch} は {default} にまだマージされていません（{detail}）。何も消していません"
    );
    eprintln!("  修正方法: {hint}。そのあと、もう一度実行する");
    Err(1)
}

/// 段階 0 の続き: before（マージの前の既定のブランチ）から既定のブランチまでの第 1 親の列に、branch の先端を 2 番目以降の
/// 親に持つマージコミットがあるか。先端が fast-forward やほかのブランチのマージで既定のブランチに入り、/git-merge の
/// `git merge --no-ff` がこのブランチのマージコミットを作っていないことを、ブランチを消す前に見つける。マージの後の
/// コミットは通す（最後のコミットの第 2 親だけを見ると、続けて積んだコミットで止まる）。ローカルのブランチが無ければ
/// （消した後のやり直し）見ない
fn merge_commit_of(branch: &str, default: &str, before: &str) -> Result<(), i32> {
    let local = format!("refs/heads/{branch}");
    // show-ref の終了 1 は「無い」。ほかの失敗を無いと読むと、確かめずにブランチを消す
    let lookup = run(&["show-ref", "--verify", "--quiet", &local]);
    match lookup.as_ref().and_then(|o| o.status.code()) {
        Some(0) => {}
        Some(1) => return Ok(()),
        _ => {
            if let Some(o) = &lookup {
                eprint!("{}", String::from_utf8_lossy(&o.stderr));
            }
            eprintln!(
                "ERROR: ローカルのブランチ {branch} の有無を確かめられません（git show-ref が失敗）。何も消していません"
            );
            return Err(1);
        }
    }
    let (Some(tip), Some(merges)) = (
        git(&[
            "rev-parse",
            "--verify",
            "-q",
            &format!("{local}^{{commit}}"),
        ]),
        git(&[
            "rev-list",
            "--first-parent",
            "--merges",
            "--parents",
            &format!("{before}..refs/heads/{default}"),
        ]),
    ) else {
        eprintln!(
            "ERROR: {branch} のマージコミットを確かめられません（git rev-parse か git rev-list が失敗）。何も消していません"
        );
        return Err(1);
    };
    // 行は「マージコミット 第 1 親 第 2 親 …」
    if merges
        .lines()
        .any(|l| l.split_whitespace().skip(2).any(|p| p == tip))
    {
        return Ok(());
    }
    eprintln!(
        "ERROR: {branch} の先端 {tip} は {default} に入っているが、{before} の後の {default} に、それを第 2 親に持つマージコミットがありません（fast-forward で入った、ほかのブランチのマージで入った、または第 2 引数がマージの前の {default} でない）。何も消していません"
    );
    eprintln!(
        "  修正方法: 先に、第 2 引数がマージの第 1 親（マージの前の {default}）かを確かめる。合っていれば、git log --first-parent --oneline {before}..{default} で入り方を確かめる。fast-forward で、その後に積んだコミットが {default} に無ければ、{default} の worktree で git reset --keep {before} で戻してから git merge --no-ff {branch} をやり直し、そのマージの第 1 親を第 2 引数に渡して、もう一度実行する（戻さずにマージをやり直すと、Already up to date で何もしない）。後に積んだコミットがあるか、ほかのブランチのマージで入ったなら、戻さずにユーザーに確認する"
    );
    Err(1)
}

/// 段階 2: 既定のブランチを最新にする。hook のバイナリと ~/.claude は rebuild か claude-sync で配置される。pull しただけでは
/// 古いまま動くので通知する（自動では実行しない。rebuild は sudo が要り、
/// 走っている別のセッションの hook も入れ替わる）。
/// 判定は広く取る（配置するものを 1 つずつ挙げると漏れ、多めに通知しても害は無い）
///
/// 差の起点は、呼ぶ側が渡したマージの前の既定のブランチ（/git-merge は pull より前に手元で main を進めるので、pull の前後だけを
/// 見ると差が空になる）。渡されなければ pull の前の HEAD（reflog から取らないのは、reflog はマージのほかの更新も含み、
/// 期限で消え、どのエントリが今回のマージの前かを決められないため。#4）
///
/// `sync_root` は、`Ok` なら既定のブランチへ切り替える worktree（今いる worktree。claude-sync の NOTE に示す）。`Err` なら
/// 既定のブランチはどの worktree にも無く、メインの worktree（`Err` の値）は別のブランチなので、切り替えずに ref を進める
fn update_default(
    default: &str,
    base: Option<&str>,
    sync_root: Result<String, &str>,
) -> Result<(), i32> {
    // 既定のブランチがリモートの追跡ブランチを上流にしていないリポジトリ（リモートが無いか、送るためだけのリモートを
    // 追加した。/git-merge でローカルにマージした後）では最新にする先が無い。リモートの有無で決めると、上流の無い
    // merge --ff-only @{upstream} で止まる。手元のブランチの上流は、段階 0 と同じく追わない
    // for-each-ref の失敗は上流が無いことにせず止める（更新を黙って省き、NOTE も出さずに続けてしまう）。既定のブランチへ
    // 切り替える前に読み、止めるときに出力に無い切り替えを残さない
    let Some(upstream) = git(&[
        "for-each-ref",
        "--format=%(upstream)",
        &format!("refs/heads/{default}"),
    ]) else {
        eprintln!(
            "ERROR: {default} の上流を確かめられません（git for-each-ref が失敗）。ここまでの出力の段階は済み、ローカルのブランチは残っています"
        );
        eprintln!(
            "  修正方法: git for-each-ref が失敗する原因（ref の破損など）を直して、もう一度実行する"
        );
        return Err(1);
    };
    let local = format!("refs/heads/{default}");
    if sync_root.is_ok() && git(&["branch", "--show-current"]).as_deref() != Some(default) {
        step(&["switch", "-q", default])?;
    }
    let mut before = base
        .map(str::to_string)
        .or_else(|| git(&["rev-parse", &local]))
        .unwrap_or_default();
    if upstream.starts_with("refs/remotes/") {
        step(&["fetch", "-q", "--prune"])?;
        if base.is_none() {
            before = git(&["rev-parse", &local]).unwrap_or_default();
        }
        if sync_root.is_ok() {
            // pull は FETCH_HEAD を読み、同じ clone の別の fetch が書き換えると Cannot rebase onto multiple branches で止まる。
            // fetch の後の追跡ブランチへ進める merge は FETCH_HEAD に頼らない
            step(&["merge", "-q", "--ff-only", "@{upstream}"])?;
        } else {
            fast_forward_ref(default, &upstream)?;
        }
    } else if upstream.is_empty() && ok(&["remote", "get-url", "origin"]) {
        // -u を付けずに push した clone では、GitHub でマージした既定のブランチが手元に来ないまま古く残る。origin に
        // 絞るのは、ほかの名前の送るためだけのリモート（バックアップや別のホスト）は上流にしない構成で、マージの
        // たびに通知すると要らない NOTE になるため（予約のタグも origin を取ってくる先にしている）
        println!(
            "NOTE: {default} にリモートの上流が無いので、{default} の更新を省いた（origin で {default} を進めたなら、git fetch origin && git branch -u origin/{default} {default} で上流を設定して pull する。NOTE の配備の判定は手元の {default} の差だけを見た）"
        );
    }
    // ~/.claude の配置の元（ハーネス）は同期のコマンド（claude-setup の crate。古いバージョンの clone と、
    // ハーネスを分ける前の nixfiles は claude-sync.sh）を持ち、rebuild する構成のリポジトリ（nixfiles）は
    // nix-rebuild.sh を持つ
    // 目印は差の起点と HEAD のどちらかにあればよい（目印を消すコミットを取り込んでも、その変更に通知が要る）。
    // ls-tree は、無いときは空の出力で成功し、オブジェクトの破損などでは失敗する。後者は無いことにせず止める
    let has = |path: &str| -> Result<bool, i32> {
        for rev in [before.as_str(), local.as_str()] {
            match git(&["ls-tree", "--name-only", rev, "--", path]) {
                Some(s) if !s.is_empty() => return Ok(true),
                Some(_) => {}
                None => {
                    eprintln!(
                        "ERROR: {rev} の {path} の有無を確かめられません（git ls-tree が失敗）"
                    );
                    return Err(1);
                }
            }
        }
        Ok(false)
    };
    let harness = has("crates/claude-setup/Cargo.toml")?;
    let has_sync = harness || has("modules/home/scripts/claude-sync.sh")?;
    let has_rebuild = has("modules/home/scripts/nix-rebuild.sh")?;
    let changed = |paths: &[&str]| {
        let mut args = vec!["diff", "--name-only", before.as_str(), local.as_str(), "--"];
        args.extend(paths);
        git(&args).is_some_and(|s| !s.is_empty())
    };
    if has_rebuild {
        if changed(&["modules", "hosts", "secrets", "flake.nix", "flake.lock"]) {
            println!(
                "NOTE: rebuild が要る（modules、hosts、secrets か flake が変わった）。nix-rebuild rebuild まで hook や設定は古いバージョンのまま動く"
            );
        }
    } else if has_sync
        && changed(&[
            "crates",
            "nix",
            "claude-settings.json",
            "flake.nix",
            "flake.lock",
        ])
    {
        // ハーネスの hook とモジュールは、取り込む側（nixfiles）の lock が固定したバージョンで配置されるので、
        // lock を進めてから rebuild する
        println!(
            "NOTE: lock の更新と rebuild が要る（crates、nix、claude-settings.json か flake が変わった）。取り込む側（nixfiles）で nix-rebuild update を実行するまで hook や設定は古いバージョンのまま動く"
        );
    }
    // 配布元（同期のコマンドが置くもの）。claude-setup の crate を crates/ に持つバージョンのハーネスは claude、
    // config、共通の辞書で、.claude はこのリポジトリだけの指示とスキル（その場で読まれ、配布しない。
    // このバージョンはどれも claude/ を持つ）。
    // claude-sync.sh を持つバージョン（古いバージョンのハーネスと、ハーネスを分ける前の nixfiles）は .claude が配布元。
    // 同期のコマンドを持たないリポジトリの .claude はプロジェクトの指示で、何も通知しない
    let sources: &[&str] = if harness {
        &["claude", "config", "crates/ja-terms/prh.yml"]
    } else {
        &["claude", "config", ".claude"]
    };
    if has_sync && changed(sources) {
        // 引数なしの claude-sync は既定の clone を読む。pull したのがそこと限らないので、このリポジトリを元に渡す形で示す
        let sync_cmd = match &sync_root {
            Ok(root) => format!("claude-sync {}", sh_word(root)),
            // メインの worktree を渡すと、そこに取り出した別のブランチのバージョンを配布する
            Err(main_root) => format!(
                "{default} を取り出した worktree での claude-sync（git worktree add <パス> {default} && claude-sync <パス>。{default} はどの worktree にも無く、メインの worktree {} は {default} でない HEAD（別のブランチか detached HEAD）なので、渡すとそのバージョンを配布する）",
                sh_word(main_root)
            ),
        };
        if has_rebuild {
            println!(
                "NOTE: claude-sync が要る（配布元が変わった）。{sync_cmd} か rebuild まで ~/.claude は古いバージョンのまま"
            );
        } else {
            println!(
                "NOTE: claude-sync が要る（配布元が変わった）。{sync_cmd} まで ~/.claude は古いバージョンのまま。取り込む側（nixfiles）の lock を進める前に rebuild すると、lock が固定した古いバージョンに戻る"
            );
        }
    }
    Ok(())
}

/// どの worktree も切り替えずに、既定のブランチを上流へ fast-forward する（merge --ff-only と同じく、上流が手元に
/// 入っていれば何もせず、進められなければ止める）
fn fast_forward_ref(default: &str, upstream: &str) -> Result<(), i32> {
    let local = format!("refs/heads/{default}");
    // fetch . は手元が上流より先にあると non-fast-forward で拒むので、先に見て何もしない
    match run(&["merge-base", "--is-ancestor", upstream, &local]) {
        Some(o) if o.status.success() => return Ok(()),
        Some(o) if o.status.code() == Some(1) => {}
        _ => {
            eprintln!(
                "ERROR: {upstream} が {default} に入っているかを確かめられません（git merge-base が失敗）。どの worktree も切り替えていません。ローカルのブランチは残っています"
            );
            return Err(1);
        }
    }
    // update-ref でなく fetch . にするのは、fast-forward でなければ拒み、どこかの worktree で取り出し中（rebase や bisect の
    // 途中を含む）のブランチも拒むため（worktree の一覧を読んだ後に、ほかのセッションが取り出すことがある）。FETCH_HEAD は
    // 書かない（同じ clone の pull が読むものを書き換えない）
    let out = run(&[
        "fetch",
        "-q",
        "--no-write-fetch-head",
        ".",
        &format!("{upstream}:{local}"),
    ]);
    if out.as_ref().is_some_and(|o| o.status.success()) {
        return Ok(());
    }
    if let Some(o) = &out {
        eprint!("{}", String::from_utf8_lossy(&o.stderr));
    }
    eprintln!(
        "ERROR: {default} を {upstream} へ fast-forward できません（分岐しているか、ほかの worktree が {default} を取り出した）。どの worktree も切り替えていません。ローカルのブランチは残っています"
    );
    eprintln!(
        "  修正方法: git log {default}...{upstream} で分岐を、git worktree list で取り出しを確かめて直してから、もう一度実行する"
    );
    Err(1)
}

/// 段階 3: 番号の予約のタグ。記録の形と番号の規則は design-records が持つ。既定のブランチ（リモートがあればリモートの）の
/// 履歴に無い記録のタグは消さない（消すと番号が再利用される）。解放できないときは、タグを残して後片付けを続ける（タグが
/// 残っても番号は再利用されず、次の prune で消える）。prune そのものが失敗したら止める。予約のタグは origin にある。
/// 2 の fetch は既定のブランチの追うリモートに行くので、fork のように upstream を追っていると origin に行かない
fn reservations() -> Result<(), i32> {
    let reachable = !ok(&["remote", "get-url", "origin"])
        || ok(&[
            "fetch",
            "-q",
            "--no-tags",
            "origin",
            "refs/tags/adr-*:refs/tags/adr-*",
            "refs/tags/issue-*:refs/tags/issue-*",
        ]);
    if git(&["tag", "--list", "adr-*", "issue-*"])
        .unwrap_or_default()
        .is_empty()
    {
        println!("RESERVATIONS_RELEASED: none");
        return Ok(());
    }
    if !design_records_available() {
        println!(
            "RESERVATIONS_RELEASED: skipped (design-records が PATH に無い。予約のタグは残した)"
        );
        return Ok(());
    }
    if !reachable {
        println!("RESERVATIONS_RELEASED: kept (origin に届かない。予約のタグは残した)");
        return Ok(());
    }
    match Command::new(tool("design-records").unwrap_or_else(|| PathBuf::from("design-records")))
        .arg("prune")
        .stderr(std::process::Stdio::inherit())
        .output()
    {
        Err(_) => {
            println!(
                "RESERVATIONS_RELEASED: skipped (design-records が PATH に無い。予約のタグは残した)"
            );
            Ok(())
        }
        Ok(o) if o.status.success() => {
            let released: Vec<String> = String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            println!(
                "RESERVATIONS_RELEASED: {}",
                if released.is_empty() {
                    "none".to_string()
                } else {
                    released.join(" ")
                }
            );
            Ok(())
        }
        Ok(_) => {
            eprintln!(
                "ERROR: 予約のタグを解放できません（design-records prune が失敗）。原因を直してから、もう一度実行してください"
            );
            Err(1)
        }
    }
}

fn design_records_available() -> bool {
    tool("design-records").is_some()
}

/// 段階 5: リモートのブランチを消す
fn remote_branch(branch: &str, remote: &str, default: &str) -> Result<(), i32> {
    // 消すかの判定は、追跡ブランチでなく ls-remote が返す今の先端で行う。追跡ブランチは、既定のブランチに上流が無いと
    // 段階 2 で fetch されず、ほかの clone が push した後も古いまま残る
    let branch_ref = format!("refs/heads/{branch}");
    let default_ref = format!("refs/heads/{default}");
    if !ok(&["remote", "get-url", remote]) {
        println!("REMOTE_BRANCH: none");
        return Ok(());
    }
    // 失敗を空の出力にすると、届かないリモートに残るブランチを none と報告する
    let heads = match run(&["ls-remote", "--heads", remote, &branch_ref, &default_ref]) {
        Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        other => {
            let err = other
                .map(|o| {
                    String::from_utf8_lossy(&o.stderr)
                        .trim_end()
                        .replace('\n', " ")
                })
                .unwrap_or_default();
            println!(
                "REMOTE_BRANCH: kept ({remote} のブランチを確かめられない（git ls-remote が失敗: {err}）。届かない原因（ネットワークや認証）を直してから、残っていれば消す)"
            );
            return Ok(());
        }
    };
    let tip = |name: &str| {
        heads.lines().find_map(|l| {
            let (sha, r) = l.split_once('\t')?;
            (r == name).then(|| sha.to_string())
        })
    };
    let Some(branch_tip) = tip(&branch_ref) else {
        println!("REMOTE_BRANCH: none");
        return Ok(());
    };
    let default_tip = tip(&default_ref);
    let repos = match push_repos(remote) {
        Ok(repos) => repos,
        Err(why) => {
            println!("REMOTE_BRANCH: kept (open PR の有無を確認できない: {why})");
            return Ok(());
        }
    };
    // gh の既定のリポジトリは、push 先を GitHub と読めなくても探す。ssh の Host の別名（git@github-work:...）は
    // GitHub と読めないが、消すと GitHub の PR が閉じる。ローカルのミラーを消すときにも探して残しすぎるが、消しすぎない。
    // base は push 先のリポジトリだけを探す（上の PR の付け替えのコマンドに -R のリポジトリが要る）
    let in_default = gh_has_default();
    if !repos.is_empty() || in_default {
        if !gh_available() {
            println!("REMOTE_BRANCH: kept (gh がないため open PR の有無を確認できない)");
            return Ok(());
        }
        match head_prs(branch, &repos, in_default) {
            None => {
                println!("REMOTE_BRANCH: kept (open PR の有無を確認できない: gh pr list が失敗)");
                return Ok(());
            }
            Some(0) => {}
            Some(n) => {
                println!("REMOTE_BRANCH: kept (open PR {n} 件の head。削除すると PR が閉じる)");
                return Ok(());
            }
        }
    }
    // リモートのブランチの先端が手元の既定のブランチに無ければ、マージした後のほかの clone の push か、squash か rebase の
    // マージか、fetch していない先端（既定のブランチに上流が無い）。既定のブランチを push してもそのコミットは入らない
    // ので、下の push してから消す手順を示さずに残す
    let stacked = stacked_prs(branch, &repos);
    let has_commit = |sha: &str| ok(&["cat-file", "-e", &format!("{sha}^{{commit}}")]);
    // 手元を確かめて要らないと決めて消しても上の PR が閉じるので、残す理由に上の PR も添える
    let on_top = match &stacked {
        Stacked::Found(found) => format!(
            "。{}の base でもある（消すと GitHub がそれらの PR を閉じる。消す前に付け替えるか閉じる）",
            listed(found)
        ),
        Stacked::Unknown(why) => {
            format!("。{branch} を base にした open PR の有無も確認できない: {why}")
        }
        Stacked::None => String::new(),
    };
    let fetched = has_commit(&branch_tip);
    if !(fetched && ok(&["merge-base", "--is-ancestor", &branch_tip, &default_ref])) {
        let fetch_first = if fetched {
            String::new()
        } else {
            format!("git fetch {remote} で取ってから、")
        };
        println!(
            "REMOTE_BRANCH: kept ({remote}/{branch} に {default} に無いコミットがある。マージの後のほかの clone の push、squash か rebase のマージ、fetch していない先端のどれかなので、{fetch_first}取り込むか要らないかを確かめてから消す{on_top})"
        );
        return Ok(());
    }
    if let Some(d) = default_tip.as_deref().filter(|d| !has_commit(d)) {
        println!(
            "REMOTE_BRANCH: kept ({remote}/{default}（{d}）が手元に無い。git fetch {remote} で取ってから、含むかを確かめて消す{on_top})"
        );
        return Ok(());
    }
    // リモートの既定のブランチがブランチの先端を含まなければ、消すとマージした内容がリモートのどの ref にも残らない
    // （ローカルでマージしただけで push していない）。push するかはユーザーが決めるので、残して通知する。上の PR が
    // あれば、push の後に消すだけでも閉じるので、ここでも示す
    if !default_tip.is_some_and(|d| ok(&["merge-base", "--is-ancestor", &branch_tip, &d])) {
        let unpushed = format!("{remote}/{default} がブランチの先端をまだ含まない");
        match stacked {
            // push していない既定のブランチへ付け替えると、上の PR の差分にこのブランチのコミットが入るので、push を先に書く
            Stacked::Found(found) => println!(
                "REMOTE_BRANCH: kept ({unpushed}。{}の base でもある。{default} を push し、次のコマンドで上の PR の base を付け替えてから（要らない PR なら閉じてから）、ブランチを消す)\n{}",
                listed(&found),
                commands(&found, branch, remote, default)
            ),
            Stacked::Unknown(why) => println!(
                "REMOTE_BRANCH: kept ({unpushed}。{default} を push してから消す。{branch} を base にした open PR の有無も確認できない: {why})"
            ),
            Stacked::None => {
                println!("REMOTE_BRANCH: kept ({unpushed}。{default} を push してから消す)")
            }
        }
        return Ok(());
    }
    match stacked {
        Stacked::Found(found) => {
            println!(
                "REMOTE_BRANCH: kept ({}の base。削除すると GitHub がそれらの PR を閉じ、閉じた PR は base を付け替えられない。\
                 次のコマンドで上の PR の base を付け替えてから（要らない PR なら閉じてから）、ブランチを消す)\n{}",
                listed(&found),
                commands(&found, branch, remote, default)
            );
            Ok(())
        }
        Stacked::Unknown(why) => {
            println!(
                "REMOTE_BRANCH: kept ({branch} を base にした open PR の有無を確認できない: {why})"
            );
            Ok(())
        }
        Stacked::None => {
            if delete_remote_branch(branch, remote, &branch_tip)? {
                println!("REMOTE_BRANCH: deleted");
            }
            Ok(())
        }
    }
}

/// 判定に使った先端（tip）を lease にして消す。消したら true、残したら false。
/// 先端は url から読むので、url と食い違う pushurl は push の前に push 先ごとの先端で見つけ、どこへも送らずに残す。
/// git push は push 先ごとに送り、拒まれた先や届かない先があっても残りへ送るので、tip と違う先端か読めない push 先が
/// あれば送らない。前の確認と push の間の push は lease で拒まれるが、ほかの push 先からは消える（そのときは消えた
/// push 先を通知する）。
/// ブランチの無い push 先があると、ほかの push 先から消した後で git push は失敗する。失敗の文言（ロケールで変わる）
/// では見分けず、push 先ごとの今の先端で決める。どこにも無ければ消せたとし、確かめられなければ、push の標準エラーを
/// 出してその終了コードで終える
fn delete_remote_branch(branch: &str, remote: &str, tip: &str) -> Result<bool, i32> {
    let refname = format!("refs/heads/{branch}");
    // push 先の一覧を読めなければ、確かめずに送ると一部の push 先だけが消えうるので残す
    let Some(before) = push_tips(remote, &refname) else {
        println!(
            "REMOTE_BRANCH: kept ({remote} の push 先を読めない（git remote get-url --push --all が失敗）。push 先ごとの先端を確かめられないので、原因を直してから消す)"
        );
        return Ok(false);
    };
    if kept_for_moved(&before, None, branch, remote, tip) {
        return Ok(false);
    }
    let unread: Vec<String> = before
        .iter()
        .filter(|(_, sha)| sha.is_none())
        .map(|(url, _)| shown_url(url))
        .collect();
    if !unread.is_empty() {
        println!(
            "REMOTE_BRANCH: kept (push 先の {} を読めない（git ls-remote が失敗）。git push は読める push 先からだけ消すので、届かない原因（ネットワークや認証）を直してから消す)",
            unread.join("、")
        );
        return Ok(false);
    }
    let lease = format!("--force-with-lease={refname}:{tip}");
    let out = match Command::new("git")
        .args(["push", "-q", &lease, remote, "--delete", branch])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("ERROR: git を起動できません: {e}");
            return Err(1);
        }
    };
    let err = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        eprint!("{err}");
        return Ok(true);
    }
    if let Some(after) = push_tips(remote, &refname).filter(|t| t.iter().all(|(_, s)| s.is_some()))
    {
        if kept_for_moved(&after, Some(&before), branch, remote, tip) {
            // ほかの push 先の lease でない失敗（認証など）も、ここで見せる
            eprint!("{err}");
            return Ok(false);
        }
        if after.iter().all(|(_, sha)| sha.as_deref() == Some("")) {
            println!(
                "NOTE: git push {remote} --delete {branch} は失敗したが（{}）、どの push 先にも {branch} が無いことを確かめた",
                err.trim().replace('\n', " ")
            );
            return Ok(true);
        }
    }
    eprint!("{err}");
    Err(crate::child::exit_code(out.status))
}

/// push 先の URL と、その先端（空ならブランチが無い。読めない push 先は None）
type PushTips = Vec<(String, Option<String>)>;

/// push 先（git remote get-url --push --all）ごとの refname の先端。push 先の一覧を読めないか空なら None。
/// 書き換えた先の URL を渡すと、ls-remote は insteadOf をもう一度かけうる（書き換えた先が別の insteadOf の接頭辞に
/// 当たる設定だけ）。そのときは別の場所を見て消せたと通知しうるが、消しすぎる側には倒れない
fn push_tips(remote: &str, refname: &str) -> Option<PushTips> {
    let urls = git(&["remote", "get-url", "--push", "--all", remote])?;
    let tips: PushTips = urls
        .lines()
        .map(|url| {
            let sha = git(&["ls-remote", "--heads", url, refname]).map(|heads| {
                heads
                    .lines()
                    .find_map(|l| {
                        let (sha, r) = l.split_once('\t')?;
                        (r == refname).then(|| sha.to_string())
                    })
                    .unwrap_or_default()
            });
            (url.to_string(), sha)
        })
        .collect();
    (!tips.is_empty()).then_some(tips)
}

/// push 先に tip と違う先端があれば、残す理由を出して true。before（push の前の先端）があれば、push の前は tip で
/// 今は無い push 先を、もう消えた先として添える
fn kept_for_moved(
    tips: &[(String, Option<String>)],
    before: Option<&[(String, Option<String>)]>,
    branch: &str,
    remote: &str,
    tip: &str,
) -> bool {
    let moved: Vec<String> = tips
        .iter()
        .filter_map(|(url, sha)| {
            let sha = sha.as_deref().filter(|s| !s.is_empty() && *s != tip)?;
            Some(format!("{} は {sha}", shown_url(url)))
        })
        .collect();
    if moved.is_empty() {
        return false;
    }
    let had_tip = |url: &str| {
        before.is_some_and(|b| {
            b.iter()
                .any(|(u, sha)| u == url && sha.as_deref() == Some(tip))
        })
    };
    let gone: Vec<String> = tips
        .iter()
        .filter(|(url, sha)| sha.as_deref() == Some("") && had_tip(url))
        .map(|(url, _)| shown_url(url))
        .collect();
    let gone = if gone.is_empty() {
        String::new()
    } else {
        format!("。{} からはもう消えた", gone.join("、"))
    };
    println!(
        "REMOTE_BRANCH: kept (push 先の {branch} の先端が、判定に使った {remote} の先端（{tip}）と違う（{}）{gone}。判定の後のほかの clone の push か、{remote} の url と pushurl の食い違いなので、取り込むか要らないかを確かめてから消す)",
        moved.join("、")
    );
    true
}

/// git push --delete が消しに行く URL（pushurl があればその全部、無ければ url の全部）の GitHub のリポジトリ
/// （owner/name）。URL は、insteadOf と pushInsteadOf で書き換えた先（git remote get-url --push --all）と、書き換える
/// 前の設定の値の両方を読む。書き換えた先だけでは略記（gh: など）でない GitHub の URL をミラーへ書き換えた設定を、
/// 書き換える前だけでは略記を読めない。両方を読むと、書き換えた先がミラーのときに残しすぎるが、PR を閉じる側には
/// 倒れない。GitHub の URL からリポジトリを読めなければ、その理由
fn push_repos(remote: &str) -> Result<Vec<String>, String> {
    let configured = [
        format!("remote.{remote}.pushurl"),
        format!("remote.{remote}.url"),
    ]
    .iter()
    .filter_map(|key| git(&["config", "--get-all", key]))
    .find(|v| !v.is_empty())
    .unwrap_or_default();
    let rewritten = git(&["remote", "get-url", "--push", "--all", remote]).unwrap_or_default();
    let mut repos: Vec<String> = Vec::new();
    for url in configured.lines().chain(rewritten.lines()) {
        match github_repo(url) {
            // GitHub の owner と name は大文字と小文字を区別しない
            Some(repo) if !repos.iter().any(|r| r.eq_ignore_ascii_case(&repo)) => repos.push(repo),
            Some(_) => {}
            None if on_github(url) => {
                return Err(format!(
                    "{remote} の URL（{}）から GitHub のリポジトリを読めない",
                    shown_url(url)
                ));
            }
            None => {}
        }
    }
    Ok(repos)
}

/// gh が既定のリポジトリを決められそうか。gh は git remote -v の GitHub の URL か GH_REPO（空なら使わない）から
/// 決め、決められないと gh pr list は -R なしではいつも失敗する。URL はホストの一致（on_github）でなく、GitHub のホストを
/// 含むか（[`crate::github::mentions`]）で見る。gh は ssh の設定から別名（github.com-work）の実のホストを読むので、
/// ホストの一致では探さずに消しうる。決められない URL を含めても、gh が失敗して残す側に倒れる
fn gh_has_default() -> bool {
    std::env::var_os("GH_REPO").is_some_and(|v| !v.is_empty())
        || crate::github::mentions(&git(&["remote", "-v"]).unwrap_or_default())
}

/// repo（None なら gh の既定のリポジトリ）で、branch を filter（--head か --base）にした state（open か merged）の PR
/// の field の値（gh の返す新しい順。空行を除く）。gh pr list が失敗すれば、その標準エラー。-R の owner/name のホストは
/// 環境の GH_HOST で決まるので、push 先の URL から読んだホスト（[`github_repo`] の値の先頭。無ければ github.com）に
/// 固定する（crate::gh の for_repo と同じ）
fn prs(
    repo: Option<&str>,
    filter: &str,
    branch: &str,
    state: &str,
    field: &str,
) -> Result<Vec<String>, String> {
    let mut cmd = gh();
    cmd.args(["pr", "list"]);
    if let Some(repo) = repo {
        cmd.args(["-R", repo]).env("GH_HOST", repo_host(repo));
    }
    let jq = format!(".[].{field}");
    cmd.args([
        filter, branch, "--state", state, "--json", field, "--jq", &jq,
    ]);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr)
            .trim()
            .replace('\n', " ");
        return Err(if err.is_empty() {
            format!("標準エラーは空、{}", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// branch を head にした開いている PR の数（確かめられなければ None）。head のブランチを消すと GitHub はその PR を
/// 閉じる。push 先のリポジトリ（repos）と、in_default なら gh の既定のリポジトリ（fork の clone では親）を探す。fork
/// から親へ出した PR は、head が fork のブランチでも、親のリポジトリにある。同じ PR が push 先と既定のリポジトリの
/// 両方から返るので、URL で数える
fn head_prs(branch: &str, repos: &[String], in_default: bool) -> Option<usize> {
    let targets = repos
        .iter()
        .map(|r| Some(r.as_str()))
        .chain(in_default.then_some(None));
    let mut urls: Vec<String> = Vec::new();
    for repo in targets {
        for url in prs(repo, "--head", branch, "open", "url").ok()? {
            if !urls.iter().any(|u| u.eq_ignore_ascii_case(&url)) {
                urls.push(url);
            }
        }
    }
    Some(urls.len())
}

/// remote の branch を base にした開いている PR（積み重ねた上の PR）。API でブランチを消すと GitHub はそれを base にした
/// 開いている PR を閉じ、閉じた PR は base を付け替えられない
enum Stacked {
    /// 無い（push 先に GitHub のリポジトリが無ければ、消しても GitHub の PR は閉じない）
    None,
    /// 確かめられない理由
    Unknown(String),
    /// push 先の GitHub のリポジトリ（owner/name）ごとの、上の PR の番号（空のものは入れない）
    Found(Vec<(String, Vec<String>)>),
}

/// 探し方は pre-merge-check の検査 10（`stacked_prs_reason`）と揃える。上の PR は、消すブランチを持つリポジトリにある
/// ので、gh の既定のリポジトリ（fork の clone では親）ではなく、push 先のリポジトリ（`push_repos`）を探す。repos が
/// 空でなければ、呼ぶ側が gh のあることを確かめている
fn stacked_prs(branch: &str, repos: &[String]) -> Stacked {
    let mut found = Vec::new();
    for repo in repos {
        let Ok(numbers) = prs(Some(repo), "--base", branch, "open", "number") else {
            return Stacked::Unknown("gh pr list が失敗".to_string());
        };
        if !numbers.is_empty() {
            found.push((repo.clone(), numbers));
        }
    }
    if found.is_empty() {
        Stacked::None
    } else {
        Stacked::Found(found)
    }
}

/// 上の PR の件数と番号（`open PR 2 件（#12, #13）`。リポジトリが複数なら `owner/name#12`）
fn listed(found: &[(String, Vec<String>)]) -> String {
    let numbers: Vec<String> = found
        .iter()
        .flat_map(|(repo, numbers)| {
            let prefix = if found.len() > 1 { repo.as_str() } else { "" };
            numbers.iter().map(move |n| format!("{prefix}#{n}"))
        })
        .collect();
    format!("open PR {} 件（{}）", numbers.len(), numbers.join(", "))
}

/// 上の PR ごとの base の付け替えと、その後にブランチを消すコマンドの行（行頭に空白 2 つ）。付け替えは検査 10 と同じ形
fn commands(found: &[(String, Vec<String>)], branch: &str, remote: &str, default: &str) -> String {
    let mut lines: Vec<String> = found
        .iter()
        .flat_map(|(repo, numbers)| {
            numbers.iter().map(move |n| {
                format!(
                    "  gh pr edit {n} --base {} -R {}",
                    sh_word(default),
                    sh_word(repo)
                )
            })
        })
        .collect();
    // このスクリプトのやり直しでなく、削除のコマンドを示す。ローカルのブランチを消した後は branch.<name>.remote が
    // 読めず、やり直しは origin 以外のリモートを探せない
    lines.push(format!(
        "  git push {} --delete {}",
        sh_word(remote),
        sh_word(branch)
    ));
    lines.join("\n")
}

/// URL のホストとパス（`<scheme>://[<user>@]<host>[:<port>]/<path>` の形と、git の scp の形 `[<user>@]<host>:<path>`）
fn host_and_path(url: &str) -> Option<(&str, &str)> {
    match url.split_once("://") {
        Some((_, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            Some((host.split_once(':').map_or(host, |(h, _)| h), path))
        }
        None => {
            // git は、最初の / より前に : があるものを scp の形と読む（無ければローカルのパス）
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') {
                return None;
            }
            Some((
                authority.rsplit_once('@').map_or(authority, |(_, h)| h),
                path,
            ))
        }
    }
}

/// リモートの URL のホストが GitHub（github.com か GH_HOST のホスト。[`crate::github::is_host`]）か
fn on_github(url: &str) -> bool {
    host_and_path(url).is_some_and(|(host, _)| crate::github::is_host(host))
}

/// リモートの URL が GitHub のリポジトリを指すなら、gh の `-R` の形（github.com なら owner/name、ほかのホストなら
/// host/owner/name）
fn github_repo(url: &str) -> Option<String> {
    if !on_github(url) {
        return None;
    }
    let (host, path) = host_and_path(url)?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    match path.split('/').collect::<Vec<_>>().as_slice() {
        [owner, name] if !owner.is_empty() && !name.is_empty() => {
            Some(if host.eq_ignore_ascii_case(crate::github::DEFAULT_HOST) {
                format!("{owner}/{name}")
            } else {
                format!("{}/{owner}/{name}", host.to_ascii_lowercase())
            })
        }
        _ => None,
    }
}

/// [`github_repo`] の値のホスト（owner/name なら github.com）
fn repo_host(repo: &str) -> &str {
    match repo.split('/').collect::<Vec<_>>().as_slice() {
        [host, _, _] => host,
        _ => crate::github::DEFAULT_HOST,
    }
}

/// 出力に書く URL。scheme のある URL の userinfo（https://user:token@host の user:token）は、セッションの記録に
/// 残さないよう、どの scheme でも取り除く（トークンを user だけに置く書き方もあり、ssh:// の user と見分けない。
/// git push も、エラーに書く URL から取り除く）。scp 形式（git@host:path）は userinfo を持たないので変えない
fn shown_url(url: &str) -> String {
    if let Some(i) = url.find("://") {
        let rest = &url[i + 3..];
        let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
        if let Some(at) = authority.rfind('@') {
            return format!("{}{}", &url[..i + 3], &rest[at + 1..]);
        }
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::{github_repo, on_github, repo_host, shown_url};
    use crate::github::Hosts;

    #[test]
    fn shown_url_drops_the_userinfo_of_urls_with_a_scheme() {
        assert_eq!(
            shown_url("https://x-access-token:ghp_x@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            shown_url("https://ghp_x@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            shown_url("ssh://git@example.com/srv/r.git"),
            "ssh://example.com/srv/r.git"
        );
        // userinfo の無い URL、scp 形式、パスの中の @ は変えない
        for url in [
            "https://github.com/o/r.git",
            "git@github.com:o/r.git",
            "/srv/a@b/r.git",
            "https://example.com/a@b/r.git",
        ] {
            assert_eq!(shown_url(url), url);
        }
    }

    #[test]
    fn on_github_matches_the_host_not_a_substring() {
        assert!(on_github("https://github.com/octo", &Hosts::with("")));
        assert!(on_github("git@GitHub.com:octo", &Hosts::with("")));
        assert!(!on_github(
            "https://github.com.mirror.example/octo/repo.git",
            &Hosts::with("")
        ));
        assert!(!on_github("/srv/github.com/repo.git", &Hosts::with("")));
    }

    #[test]
    fn github_repo_reads_https_ssh_and_scp_like_urls() {
        for url in [
            "https://github.com/octo/repo.git",
            "https://github.com/octo/repo",
            "https://github.com/octo/repo/",
            "https://user@github.com/octo/repo.git",
            "ssh://git@github.com/octo/repo.git",
            "git@github.com:octo/repo.git",
            "git@github.com:octo/repo",
            "org-123@github.com:octo/repo.git",
            "github.com:octo/repo.git",
            "ssh://git@github.com:22/octo/repo",
            "https://GitHub.com/octo/repo",
        ] {
            assert_eq!(
                github_repo(url, &Hosts::with("")).as_deref(),
                Some("octo/repo"),
                "{url}"
            );
        }
    }

    #[test]
    fn github_repo_is_none_for_other_hosts_paths_and_partial_urls() {
        for url in [
            "/srv/git/repo.git",
            "https://gitlab.com/octo/repo.git",
            "https://github.com.evil.example/octo/repo.git",
            "https://github.com/octo",
            "https://github.com/octo/repo/extra",
            "git@github.com:repo.git",
        ] {
            assert_eq!(github_repo(url, &Hosts::with("")), None, "{url}");
        }
    }

    #[test]
    fn github_repo_writes_the_host_of_a_listed_enterprise_host() {
        let hosts = Hosts::with("ghe.example.com");
        for url in [
            "git@ghe.example.com:octo/repo.git",
            "https://GHE.example.com/octo/repo",
        ] {
            assert_eq!(
                github_repo(url, &hosts).as_deref(),
                Some("ghe.example.com/octo/repo"),
                "{url}"
            );
        }
        assert_eq!(
            github_repo("git@ghe.example.com:octo/repo.git", &Hosts::with("")),
            None
        );
        assert_eq!(
            github_repo("git@github.com:octo/repo.git", &hosts).as_deref(),
            Some("octo/repo")
        );
    }

    #[test]
    fn repo_host_is_the_host_of_the_repository_or_github_com() {
        assert_eq!(repo_host("ghe.example.com/octo/repo"), "ghe.example.com");
        assert_eq!(repo_host("octo/repo"), "github.com");
    }
}
