//! `claude-hooks script post-merge-cleanup <branch>` が、マージの後にブランチと worktree を片付けることを確かめる
//! （ADR-0087。`~/.claude/scripts/post-merge-cleanup.sh` が呼ぶ）。痕跡、fetch と pull、NOTE、予約のタグ、リモートの
//! ブランチの場合分けは、sh から呼ぶ `claude/tests/scripts/git-workflow.sh` も確かめる

mod common;

use common::forget_git_env;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Repo {
    root: PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Repo {
    fn new() -> Repo {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "post-merge-cleanup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).unwrap();
        let repo = Repo { root };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("a.txt", "a\n");
        repo.commit("init");
        repo
    }

    fn app(&self) -> PathBuf {
        self.root.join("app")
    }

    fn git(&self, args: &[&str]) -> String {
        let out = forget_git_env(&mut Command::new("git"))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(self.app())
            // 利用者のグローバルの設定（グローバルの git hook など）を読まない
            .env("GIT_CONFIG_GLOBAL", self.root.join("no-global-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.app().join(path), text).unwrap();
    }

    fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }

    fn run(&self, args: &[&str]) -> Output {
        forget_git_env(&mut Command::new(env!("CARGO_BIN_EXE_claude-hooks")))
            .args(["script", "post-merge-cleanup"])
            .args(args)
            .current_dir(self.app())
            .env("GIT_CONFIG_GLOBAL", self.root.join("no-global-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_merged_branch_and_its_worktree_are_removed() {
    let repo = Repo::new();
    let wt = repo.root.join("app-feat-x");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/x",
        wt.to_str().unwrap(),
    ]);
    repo.git(&["merge", "-q", "--ff-only", "feat/x"]);
    let out = repo.run(&["feat/x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("WORKTREE_REMOVED: "), "{stdout}");
    assert!(
        stdout
            .ends_with("RESERVATIONS_RELEASED: none\nLOCAL_BRANCH: deleted\nREMOTE_BRANCH: none\n"),
        "{stdout}"
    );
    assert!(!wt.exists());
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "");
}

#[test]
fn an_unmerged_branch_is_left_as_it_is() {
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/y"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["switch", "-q", "main"]);
    let out = repo.run(&["feat/y"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("feat/y は main にまだマージされていません"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(repo.git(&["branch", "--list", "feat/y"]), "feat/y");
}

#[test]
fn a_branch_without_any_trace_changes_nothing() {
    let repo = Repo::new();
    let out = repo.run(&["feat/none"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("feat/none の痕跡"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn bad_arguments_and_the_default_branch_are_errors() {
    let repo = Repo::new();
    for args in [&[][..], &["a", "b", "c"][..], &[""][..]] {
        let out = repo.run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains("Usage: post-merge-cleanup.sh"),
            "{args:?}"
        );
    }
    let out = repo.run(&["main"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("既定ブランチ main は削除しません"));
}

#[test]
fn a_branch_checked_out_in_the_main_worktree_is_switched_away_from() {
    // worktree を作らずにメインの clone で作業したブランチ。メインの worktree は消さずに、既定のブランチへ切り替える
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/main-wt"]);
    repo.write("c.txt", "c\n");
    repo.commit("feat: c");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--ff-only", "feat/main-wt"]);
    repo.git(&["switch", "-q", "feat/main-wt"]);
    let out = repo.run(&["feat/main-wt"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("WORKTREE_REMOVED: none\n"),
        "{}",
        text(&out.stdout)
    );
    assert!(repo.app().exists());
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(repo.git(&["branch", "--list", "feat/main-wt"]), "");
}

#[test]
fn a_remote_branch_with_a_longer_name_is_not_the_branch() {
    // ls-remote の名前は末尾で一致するので、alice/fix-typo を fix-typo と取り違えない
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    repo.git(&["push", "-q", "origin", "main:refs/heads/alice/fix-typo"]);
    repo.git(&["branch", "fix-typo"]);
    let out = repo.run(&["fix-typo"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).ends_with("REMOTE_BRANCH: none\n"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn uncommitted_changes_in_the_main_worktree_stop_the_cleanup() {
    // 既定のブランチへ切り替えると、変更をそこへ持ち込む。linked worktree の remove と同じく止める
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/dirty"]);
    // 追跡しているファイルの変更（switch が既定のブランチへ持ち込むもの）
    repo.write("a.txt", "changed\n");
    let out = repo.run(&["feat/dirty"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("未コミットの変更"), "{err}");
    // マージ済みのブランチにコミットすると次の実行が止まるので、既定のブランチから作る worktree への移動を勧める。
    // git stash は guard-git-stash が止めるので勧めない
    assert!(err.contains("worktree-add.sh"), "{err}");
    assert!(err.contains("--carry-changes"), "{err}");
    assert!(!err.contains("git stash"), "{err}");
    assert_eq!(repo.git(&["branch", "--show-current"]), "feat/dirty");
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn the_fix_command_quotes_a_branch_name_the_shell_would_expand() {
    // 修正方法のコマンドはそのまま貼って打つので、git が許す $ を含むブランチ名を展開させない
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/a$b"]);
    repo.write("a.txt", "changed\n");
    let out = repo.run(&["feat/a$b"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("--from 'feat/a$b' --carry-changes"), "{err}");
}

#[test]
fn following_the_fix_for_uncommitted_changes_lets_the_rerun_clean_up() {
    // /git-merge の流れ: GitHub でない origin があり、マージはローカルの main にだけある（push の前）。origin/main は
    // マージを含まないので、そこから作ると変更の土台が無い。示す手順で変更を移せば、再実行が片付けまで進む
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "Merge feat/x", "feat/x"]);
    repo.git(&["switch", "-q", "feat/x"]);
    // マージしたブランチの上で書いた、残す変更
    repo.write("b.txt", "b\nmore\n");

    let out = repo.run(&["feat/x"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("--from feat/x --carry-changes"), "{err}");

    let carry = forget_git_env(&mut Command::new(env!("CARGO_BIN_EXE_claude-hooks")))
        .args([
            "script",
            "worktree-add",
            "fix/y",
            "--from",
            "feat/x",
            "--carry-changes",
        ])
        .current_dir(repo.app())
        .env("GIT_CONFIG_GLOBAL", repo.root.join("no-global-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert_eq!(carry.status.code(), Some(0), "{}", text(&carry.stderr));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("app-fix-y/b.txt")).unwrap(),
        "b\nmore\n"
    );

    let rerun = repo.run(&["feat/x"]);
    assert_eq!(rerun.status.code(), Some(0), "{}", text(&rerun.stderr));
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "");
}

#[test]
fn a_main_worktree_branch_with_the_default_branch_elsewhere_stops_before_changing_anything() {
    // 既定のブランチは別の worktree にあるので、メインの worktree をそこへ切り替えられない
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/elsewhere"]);
    let wt = repo.root.join("app-main");
    repo.git(&["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
    let out = repo.run(&["feat/elsewhere"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("は別の worktree"), "{err}");
    assert!(!err.contains("未コミットの変更"), "{err}");
    assert_eq!(
        repo.git(&["branch", "--list", "feat/elsewhere"]),
        "* feat/elsewhere"
    );
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn uncommitted_changes_and_the_default_branch_elsewhere_are_reported_together() {
    // 変更を移して再実行した後に、2 つ目の止まる理由を初めて知ることがないよう、1 度の実行で両方を示す
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/both"]);
    let wt = repo.root.join("app-main");
    repo.git(&["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
    repo.write("a.txt", "changed\n");
    let out = repo.run(&["feat/both"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("未コミットの変更"), "{err}");
    assert!(err.contains("は別の worktree"), "{err}");
    // 変更を残したまま切り替えると、次の実行はメインの worktree を確かめずにブランチを消すので、変更を先に移させる
    assert!(err.contains("上の ERROR を先に直してから"), "{err}");
    assert_eq!(repo.git(&["branch", "--show-current"]), "feat/both");
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn a_failing_git_status_is_not_reported_as_uncommitted_changes() {
    // 読めない index では移す変更があるか分からないので、変更を移す手順でなく、git status の失敗として示す
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/broken-index"]);
    std::fs::write(repo.app().join(".git/index"), "not an index").unwrap();
    let out = repo.run(&["feat/broken-index"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("git status"), "{err}");
    assert!(!err.contains("未コミットの変更"), "{err}");
    assert!(!err.contains("--carry-changes"), "{err}");
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn the_default_branch_is_updated_without_depending_on_fetch_head() {
    // pull.rebase の pull は FETCH_HEAD のマージの対象が 2 つ以上あると止まる（同じ clone の別の fetch が
    // FETCH_HEAD を書き換えたときに出た）。同じ症状を、branch.main.merge を 2 つにして作る
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    repo.git(&["push", "-q", "origin", "main:refs/heads/other"]);
    repo.git(&["config", "pull.rebase", "true"]);
    repo.git(&["config", "--add", "branch.main.merge", "refs/heads/other"]);
    repo.git(&["branch", "feat/x"]);
    // リモートだけが進んだ状態にする
    repo.write("b.txt", "b\n");
    repo.commit("remote only");
    repo.git(&["push", "-q", "origin", "main"]);
    let remote_tip = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    let out = repo.run(&["feat/x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), remote_tip);
}

#[test]
fn a_default_branch_without_an_upstream_skips_the_update_and_deletes_the_branch() {
    // GitHub でないリモートを足しただけで、main に上流を設定していないリポジトリ（#406）
    let repo = Repo::new();
    let bare = repo.root.join("other-host.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "r995", bare.to_str().unwrap()]);
    let wt = repo.root.join("app-feat-x");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/x",
        wt.to_str().unwrap(),
    ]);
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    repo.git(&["-C", wt.to_str().unwrap(), "add", "-A"]);
    repo.git(&["-C", wt.to_str().unwrap(), "commit", "-q", "-m", "feat: b"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("LOCAL_BRANCH: deleted"), "{stdout}");
    // 送るためだけのリモートは意図した構成なので、マージのたびに上流を設定するよう知らせない
    assert!(!stdout.contains("リモートの上流が無い"), "{stdout}");
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "");
}

#[test]
fn a_remote_that_cannot_be_read_keeps_the_branch_instead_of_reporting_none() {
    let repo = Repo::new();
    let bare = repo.root.join("other-host.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "r995", bare.to_str().unwrap()]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["push", "-q", "-u", "r995", "feat/x"]);
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    // 届かないリモート（SSH の先が落ちている）の代わりに、リモートのリポジトリを移す
    std::fs::rename(&bare, repo.root.join("moved.git")).unwrap();
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("REMOTE_BRANCH: kept (r995 のブランチを確かめられない"),
        "{stdout}"
    );
}

#[test]
fn a_default_branch_tracking_a_local_branch_is_not_updated() {
    // 最新にする先はリモートの追跡ブランチだけ。手元のブランチを上流にした main を、後片付けで進めない
    let repo = Repo::new();
    let bare = repo.root.join("other-host.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "r995", bare.to_str().unwrap()]);
    repo.git(&["branch", "develop"]);
    repo.git(&["branch", "-u", "develop", "main"]);
    repo.git(&["switch", "-q", "develop"]);
    repo.write("d.txt", "d\n");
    repo.commit("develop only");
    repo.git(&["switch", "-q", "-c", "feat/x", "main"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    let merged = repo.git(&["rev-parse", "HEAD"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["rev-parse", "main"]), merged);
    // 意図して手元のブランチを上流にしているので、リモートの上流を設定する NOTE は出さない
    assert!(
        !text(&out.stdout).contains("リモートの上流が無い"),
        "{}",
        text(&out.stdout)
    );
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "");
}

#[test]
fn an_origin_without_an_upstream_on_the_default_branch_is_noted() {
    // -u を付けずに push した clone では、GitHub でマージした main が手元に来ないまま配備の NOTE も出ない
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("NOTE: main にリモートの上流が無いので、main の更新を省いた"),
        "{stdout}"
    );
    assert!(
        stdout.contains("git fetch origin && git branch -u origin/main main"),
        "{stdout}"
    );
}

#[test]
fn a_remote_branch_moved_past_the_unfetched_tracking_ref_is_kept() {
    // main に上流が無いと fetch しないので、追跡ブランチ（r995/feat/x）は古いまま。ほかの clone が feat/x に
    // push したコミットを、古い追跡ブランチの比較で消さない
    let repo = Repo::new();
    let bare = repo.root.join("other-host.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "r995", bare.to_str().unwrap()]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["push", "-q", "-u", "r995", "feat/x"]);
    let other = repo.root.join("other-clone");
    repo.git(&[
        "clone",
        "-q",
        "-b",
        "feat/x",
        bare.to_str().unwrap(),
        other.to_str().unwrap(),
    ]);
    std::fs::write(other.join("c.txt"), "c\n").unwrap();
    repo.git(&["-C", other.to_str().unwrap(), "add", "c.txt"]);
    repo.git(&[
        "-C",
        other.to_str().unwrap(),
        "commit",
        "-q",
        "-m",
        "feat: c",
    ]);
    repo.git(&[
        "-C",
        other.to_str().unwrap(),
        "push",
        "-q",
        "origin",
        "feat/x",
    ]);
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.git(&["push", "-q", "r995", "main"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("REMOTE_BRANCH: kept (r995/feat/x に main に無いコミットがある"),
        "{stdout}"
    );
    // c は fetch していないので、確かめる前に取ってくる手順を示す
    assert!(stdout.contains("git fetch r995 で取ってから"), "{stdout}");
    // main を push しても c は入らないので、push してから消す手順を示さない
    assert!(!stdout.contains("push してから"), "{stdout}");
    assert_ne!(
        repo.git(&["ls-remote", "--heads", "r995", "refs/heads/feat/x"]),
        ""
    );
}

#[test]
fn a_remote_default_branch_missing_locally_keeps_the_branch_and_asks_to_fetch() {
    // main に上流が無いと fetch しないので、ほかの clone が進めたリモートの main は手元に無い。push を勧めると
    // non-fast-forward で拒まれる
    let repo = Repo::new();
    let bare = repo.root.join("other-host.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "r995", bare.to_str().unwrap()]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["push", "-q", "-u", "r995", "feat/x"]);
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.git(&["push", "-q", "r995", "main"]);
    let other = repo.root.join("other-clone");
    repo.git(&[
        "clone",
        "-q",
        "-b",
        "main",
        bare.to_str().unwrap(),
        other.to_str().unwrap(),
    ]);
    std::fs::write(other.join("c.txt"), "c\n").unwrap();
    repo.git(&["-C", other.to_str().unwrap(), "add", "c.txt"]);
    repo.git(&["-C", other.to_str().unwrap(), "commit", "-q", "-m", "c"]);
    repo.git(&[
        "-C",
        other.to_str().unwrap(),
        "push",
        "-q",
        "origin",
        "main",
    ]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("REMOTE_BRANCH: kept (r995/main（"),
        "{stdout}"
    );
    assert!(
        stdout.contains("が手元に無い。git fetch r995 で取ってから"),
        "{stdout}"
    );
    assert!(!stdout.contains("push してから"), "{stdout}");
}

#[test]
fn a_local_merge_without_a_remote_notes_the_rebuild_from_the_given_base() {
    let repo = Repo::new();
    // marker は before にも要るので、先に main へ入れる
    std::fs::create_dir_all(repo.app().join("modules/home/scripts")).unwrap();
    repo.write("modules/home/scripts/nix-rebuild.sh", "#!/bin/sh\n");
    repo.commit("add rebuild script");
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write(
        "modules/home/scripts/nix-rebuild.sh",
        "#!/bin/sh\n# changed\n",
    );
    repo.commit("change module");
    repo.git(&["switch", "-q", "main"]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("NOTE: rebuild が要る"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn a_base_that_is_not_an_ancestor_of_head_is_an_error() {
    let repo = Repo::new();
    repo.git(&["branch", "feat/x"]);
    let out = repo.run(&["feat/x", "refs/heads/feat/nope"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("ERROR"), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "feat/x");
}

#[test]
fn a_merge_that_deletes_the_rebuild_script_still_notes_the_rebuild() {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.app().join("modules/home/scripts")).unwrap();
    repo.write("modules/home/scripts/nix-rebuild.sh", "#!/bin/sh\n");
    repo.commit("add rebuild script");
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/y", "main"]);
    repo.git(&["rm", "-q", "-r", "modules"]);
    repo.commit("remove modules");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/y"]);
    let out = repo.run(&["feat/y", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("NOTE: rebuild が要る"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn a_base_on_an_unrelated_branch_is_an_error_that_changes_nothing() {
    let repo = Repo::new();
    repo.git(&["branch", "feat/x"]);
    repo.git(&["switch", "-q", "-c", "other"]);
    repo.write("b.txt", "b\n");
    repo.commit("unrelated");
    let unrelated = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "main"]);
    let out = repo.run(&["feat/x", &unrelated]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("の祖先ではありません"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "feat/x");
}

#[test]
fn with_a_base_a_merge_without_the_branch_tip_as_a_second_parent_is_an_error() {
    let repo = Repo::new();
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["switch", "-q", "main"]);
    // fast-forward はマージコミットを作らない（/git-merge の --no-ff のマージが済んでいない）
    repo.git(&["merge", "-q", "--ff-only", "feat/x"]);
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("第 2 親"), "{stderr}");
    assert!(stderr.contains("何も消していません"), "{stderr}");
    // 先端はもう main にあるので、マージのやり直しは「Already up to date」で何もしない。戻してからやり直す方法を示す
    assert!(
        stderr.contains(&format!("git reset --keep {before}")),
        "{stderr}"
    );
    assert!(!stderr.contains("別の worktree"), "{stderr}");
    // 戻すと消えるコミットと、第 2 引数の誤りも、戻す前に確かめさせる
    assert!(stderr.contains("後に積んだコミット"), "{stderr}");
    assert!(stderr.contains("第 2 引数がマージの第 1 親"), "{stderr}");
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "feat/x");
}

#[test]
fn with_a_base_the_merge_commit_of_the_branch_passes_even_after_later_commits() {
    let repo = Repo::new();
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.write("c.txt", "c\n");
    repo.commit("later");
    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "");
}

#[test]
fn a_push_url_with_a_newer_tip_than_the_judged_one_keeps_the_branch() {
    // 先端は url（fetch 先）で読んで判定し、削除は pushurl へ送る。pushurl の先端が判定に使った先端と違えば
    // （判定の後のほかの clone の push、同期していないミラー）、そのコミットを消さずに残す
    let repo = Repo::new();
    let mirror = repo.root.join("mirror.git");
    let primary = repo.root.join("primary.git");
    for bare in [&mirror, &primary] {
        repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    }
    repo.git(&["remote", "add", "origin", mirror.to_str().unwrap()]);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        primary.to_str().unwrap(),
    ]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    for bare in [&mirror, &primary] {
        repo.git(&["push", "-q", bare.to_str().unwrap(), "feat/x"]);
    }
    // ほかの clone が primary にだけ push したコミット
    repo.git(&["switch", "-q", "-c", "other"]);
    repo.write("c.txt", "c\n");
    repo.commit("feat: c");
    let newer = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["push", "-q", primary.to_str().unwrap(), "other:feat/x"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["branch", "-q", "-D", "other"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.git(&["push", "-q", mirror.to_str().unwrap(), "main"]);

    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("REMOTE_BRANCH: kept"), "{stdout}");
    assert!(!stdout.contains("REMOTE_BRANCH: deleted"), "{stdout}");
    assert_eq!(
        repo.git(&["ls-remote", primary.to_str().unwrap(), "refs/heads/feat/x"]),
        format!("{newer}\trefs/heads/feat/x")
    );
}

#[cfg(unix)]
#[test]
fn a_failing_for_each_ref_in_the_merge_check_stops_before_changing_anything() {
    // 上流を読めないことを上流が無いと読むと、マージ済みのブランチを未マージと報告する
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let bin = repo.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("git");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = for-each-ref ] && {{ echo 'fatal: broken ref' >&2; exit 128; }}; done\nexec {} \"$@\"\n",
            real_git.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wt = repo.root.join("app-feat-x");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/x",
        wt.to_str().unwrap(),
    ]);
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    repo.git(&["-C", wt.to_str().unwrap(), "add", "-A"]);
    repo.git(&["-C", wt.to_str().unwrap(), "commit", "-q", "-m", "feat: b"]);

    let path = format!(
        "{}:{}",
        common::sh_path(&bin),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = forget_git_env(&mut Command::new(env!("CARGO_BIN_EXE_claude-hooks")))
        .args(["script", "post-merge-cleanup", "feat/x"])
        .current_dir(repo.app())
        .env("GIT_CONFIG_GLOBAL", repo.root.join("no-global-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("for-each-ref"), "{stderr}");
    assert!(stderr.contains("broken ref"), "{stderr}");
    assert!(!stderr.contains("ブランチの先端が無い"), "{stderr}");
    assert!(wt.exists());
    assert_eq!(repo.git(&["branch", "--list", "feat/x"]), "+ feat/x");
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn a_push_url_with_a_newer_tip_keeps_the_branch_on_every_push_url() {
    // git push は push 先ごとに送り、lease で拒まれた先があっても残りへ送る。先端が判定のままの push 先だけを
    // 消すと、残したと報告しながら push 先が食い違うので、どれかが違えばどこへも送らない
    let repo = Repo::new();
    let mirror = repo.root.join("mirror.git");
    let same = repo.root.join("same.git");
    let moved = repo.root.join("moved.git");
    for bare in [&mirror, &same, &moved] {
        repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    }
    repo.git(&["remote", "add", "origin", mirror.to_str().unwrap()]);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        same.to_str().unwrap(),
    ]);
    repo.git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        moved.to_str().unwrap(),
    ]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    let tip = repo.git(&["rev-parse", "HEAD"]);
    for bare in [&mirror, &same, &moved] {
        repo.git(&["push", "-q", bare.to_str().unwrap(), "feat/x"]);
    }
    repo.git(&["switch", "-q", "-c", "other"]);
    repo.write("c.txt", "c\n");
    repo.commit("feat: c");
    repo.git(&["push", "-q", moved.to_str().unwrap(), "other:feat/x"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["branch", "-q", "-D", "other"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.git(&["push", "-q", mirror.to_str().unwrap(), "main"]);

    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("REMOTE_BRANCH: kept"));
    assert_eq!(
        repo.git(&["ls-remote", same.to_str().unwrap(), "refs/heads/feat/x"]),
        format!("{tip}\trefs/heads/feat/x")
    );
}

#[test]
fn an_unreadable_push_url_keeps_the_branch_on_every_push_url() {
    // 読めない push 先では先端を確かめられず、git push は読める push 先からだけ消すので、どこへも送らずに残す
    let repo = Repo::new();
    let mirror = repo.root.join("mirror.git");
    let same = repo.root.join("same.git");
    let missing = repo.root.join("missing.git");
    for bare in [&mirror, &same] {
        repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    }
    repo.git(&["remote", "add", "origin", mirror.to_str().unwrap()]);
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        same.to_str().unwrap(),
    ]);
    repo.git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        missing.to_str().unwrap(),
    ]);
    let before = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "-c", "feat/x"]);
    repo.write("b.txt", "b\n");
    repo.commit("feat: b");
    let tip = repo.git(&["rev-parse", "HEAD"]);
    for bare in [&mirror, &same] {
        repo.git(&["push", "-q", bare.to_str().unwrap(), "feat/x"]);
    }
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "feat/x"]);
    repo.git(&["push", "-q", mirror.to_str().unwrap(), "main"]);

    let out = repo.run(&["feat/x", &before]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("REMOTE_BRANCH: kept"),
        "{}",
        text(&out.stdout)
    );
    assert_eq!(
        repo.git(&["ls-remote", same.to_str().unwrap(), "refs/heads/feat/x"]),
        format!("{tip}\trefs/heads/feat/x")
    );
}

#[test]
fn another_branch_in_the_main_worktree_stays_when_no_worktree_has_the_default_branch() {
    // メインの worktree がほかのセッションの作業中のブランチを取り出していて、既定のブランチはどの worktree にも無い。
    // linked worktree のブランチを片付けても、メインの worktree のブランチと未コミットの変更はそのまま残る
    let repo = Repo::new();
    repo.git(&["switch", "-q", "-c", "feat/a"]);
    let wt = repo.root.join("app-feat-b");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/b",
        wt.to_str().unwrap(),
        "main",
    ]);
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    repo.git(&["-C", wt.to_str().unwrap(), "add", "-A"]);
    repo.git(&["-C", wt.to_str().unwrap(), "commit", "-q", "-m", "feat: b"]);
    repo.git(&["update-ref", "refs/heads/main", "refs/heads/feat/b"]);
    repo.write("wip.txt", "wip\n");
    let out = repo.run(&["feat/b"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["branch", "--show-current"]), "feat/a");
    assert!(repo.app().join("wip.txt").exists());
    assert!(!wt.exists());
    assert_eq!(repo.git(&["branch", "--list", "feat/b"]), "");
    // 一時に作った worktree を残さない
    assert_eq!(
        repo.git(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[test]
fn the_default_branch_is_updated_without_switching_the_main_worktree() {
    // GitHub でマージした（リモートの既定のブランチが進んだ）後も、メインの worktree を既定のブランチへ切り替えずに、
    // 手元の既定のブランチを追跡ブランチへ進める
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    repo.git(&["switch", "-q", "-c", "feat/a"]);
    let wt = repo.root.join("app-feat-b");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/b",
        wt.to_str().unwrap(),
        "main",
    ]);
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    repo.git(&["-C", wt.to_str().unwrap(), "add", "-A"]);
    repo.git(&["-C", wt.to_str().unwrap(), "commit", "-q", "-m", "feat: b"]);
    repo.git(&["push", "-q", "origin", "feat/b:main"]);
    let out = repo.run(&["feat/b"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["branch", "--show-current"]), "feat/a");
    assert_eq!(
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "origin/main"])
    );
    assert_eq!(repo.git(&["branch", "--list", "feat/b"]), "");
    assert_eq!(
        repo.git(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

/// メインの worktree は feat/a、main はどの worktree にも無く、linked worktree の feat/b を main に入れた状態を作る。
/// feat/b の worktree のパスを返す
fn merged_in_a_linked_worktree_while_main_is_nowhere(repo: &Repo, path: &str) -> PathBuf {
    repo.git(&["switch", "-q", "-c", "feat/a"]);
    let wt = repo.root.join("app-feat-b");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/b",
        wt.to_str().unwrap(),
        "main",
    ]);
    let file = wt.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "b\n").unwrap();
    repo.git(&["-C", wt.to_str().unwrap(), "add", "-A"]);
    repo.git(&["-C", wt.to_str().unwrap(), "commit", "-q", "-m", "feat: b"]);
    wt
}

#[test]
fn a_detached_head_in_the_main_worktree_stays_when_no_worktree_has_the_default_branch() {
    let repo = Repo::new();
    merged_in_a_linked_worktree_while_main_is_nowhere(&repo, "b.txt");
    repo.git(&["update-ref", "refs/heads/main", "refs/heads/feat/b"]);
    repo.git(&["switch", "-q", "--detach", "feat/a"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let out = repo.run(&["feat/b"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(repo.git(&["branch", "--show-current"]), "");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["branch", "--list", "feat/b"]), "");
}

#[test]
fn a_default_branch_diverged_from_its_upstream_stops_without_switching_the_main_worktree() {
    let repo = Repo::new();
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    merged_in_a_linked_worktree_while_main_is_nowhere(&repo, "b.txt");
    repo.git(&["update-ref", "refs/heads/main", "refs/heads/feat/b"]);
    // リモートの main は、手元の main に無いコミットで進んでいる
    repo.git(&["switch", "-q", "-c", "other", "origin/main"]);
    repo.write("o.txt", "o\n");
    repo.commit("feat: o");
    repo.git(&["push", "-q", "origin", "other:main"]);
    repo.git(&["switch", "-q", "feat/a"]);
    let main = repo.git(&["rev-parse", "main"]);
    let out = repo.run(&["feat/b"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("分岐していて、fast-forward できません"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(repo.git(&["branch", "--show-current"]), "feat/a");
    assert_eq!(repo.git(&["rev-parse", "main"]), main);
    assert_eq!(repo.git(&["branch", "--list", "feat/b"]), "feat/b");
}

#[test]
fn the_sync_note_does_not_name_the_main_worktree_holding_another_branch() {
    // ハーネスの配る元を変えたとき、claude-sync にメインの worktree を渡すと、そこの別のブランチの版を配ってしまう
    let repo = Repo::new();
    repo.write("Cargo.toml", "");
    std::fs::create_dir_all(repo.app().join("crates/claude-setup")).unwrap();
    repo.write("crates/claude-setup/Cargo.toml", "");
    repo.commit("harness");
    let bare = repo.root.join("origin.git");
    repo.git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    merged_in_a_linked_worktree_while_main_is_nowhere(&repo, "claude/skills/x.md");
    repo.git(&["push", "-q", "origin", "feat/b:main"]);
    let out = repo.run(&["feat/b"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let note = stdout
        .lines()
        .find(|l| l.starts_with("NOTE: claude-sync が要る"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(
        note.contains("main を取り出した worktree での claude-sync"),
        "{note}"
    );
    assert!(
        !note.contains(&format!(
            "claude-sync {}",
            repo.git(&["rev-parse", "--show-toplevel"])
        )),
        "{note}"
    );
}
