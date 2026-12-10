//! `claude-setup sync` が、ハーネスの claude（CLAUDE.md、commands、skills、scripts）を ~/.claude に同期すること
//! （ADR-0084）。
//!
//! - CLAUDE.md、skills、scripts はソースが正として、内容の違うファイルを上書きする（サイズと mtime が同じでも）
//! - commands は既にあるファイルを残す。ソースに無いファイルは、前の同期の一覧（~/.claude/.claude-sync-manifest）に
//!   あるもの（skills、scripts の配布した物）だけを消し、手で追加したものは残す
//! - 引数なしは既定の clone（ホームの下の nix/claude-harness）を、既定のブランチで、同期する場所に未コミットの変更が
//!   無ければ `git pull --ff-only` してから同期する。どれかに当たれば、~/.claude を変えずに 1 で止まる
//! - 引数を渡せば pull せず、その場所の今の内容を同期する
//! - ソースの config/markdownlint/config は、ソースが正として ~/.config/markdownlint/config に置く（ADR-0093）。
//!   crates/ja-terms/prh.yml（ja-terms の共通の辞書）も同じく ~/.config/ja-terms/prh.yml に置く（ADR-0097）

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 一時のホームと、そこで動かす git と claude-setup。テストが落ちても消す（親を指すリンクを target の下に
/// 残すと、target を辿るツールが止まらなくなる）
struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new() -> Home {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "sync-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(
            dir.join("home/.gitconfig"),
            "[user]\n\tname = test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        Home(dir)
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn dest(&self, rel: &str) -> PathBuf {
        self.home().join(".claude").join(rel)
    }

    fn clone_dir(&self) -> PathBuf {
        self.home().join("nix/claude-harness")
    }

    fn env(&self, command: &mut Command) {
        // 外の git（hook の中で走るテストや git -c）が渡す GIT_* を取り除く（ほかの crate のテストと同じ）
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("GIT_CONFIG_GLOBAL", self.home().join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        self.env(&mut command);
        let out = command.current_dir(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn sync(&self, source: Option<&Path>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
        self.env(&mut command);
        command.arg("sync");
        if let Some(source) = source {
            command.arg(source);
        }
        command.current_dir(&self.0).output().unwrap()
    }

    /// 引数なしの同期が成功すること
    fn sync_default(&self) {
        let out = self.sync(None);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    /// 引数なしの同期が、1 で、理由に want を含めて止まり、~/.claude の CLAUDE.md を変えないこと
    fn stops(&self, want: &str) {
        let before = read(&self.dest("CLAUDE.md"));
        let out = self.sync(None);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains(want), "{want}: {}", stderr(&out));
        assert_eq!(read(&self.dest("CLAUDE.md")), before);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|_| "(ファイルが無い)".to_string())
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// clone の CLAUDE.md を書き換えてコミットし、origin に push する
fn advance(home: &Home, clone: &Path, text: &str) {
    write(&clone.join("claude/CLAUDE.md"), text);
    home.git(clone, &["add", "claude/CLAUDE.md"]);
    home.git(clone, &["commit", "-qm", &format!("docs: {text}")]);
    home.git(clone, &["push", "-q", "origin", "HEAD"]);
}

/// origin（bare）と、そこから clone した既定の clone と、もう 1 つの clone（origin を進める）を作る
fn clones(home: &Home) -> PathBuf {
    let origin = home.0.join("origin.git");
    home.git(&home.0, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    let clone = home.clone_dir();
    std::fs::create_dir_all(clone.parent().unwrap()).unwrap();
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    advance(home, &clone, "v1");
    let other = home.0.join("other");
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    other
}

#[test]
fn overwrites_changed_files_and_keeps_existing_commands() {
    let home = Home::new();
    let src = home.0.join("src");
    for (rel, text) in [
        ("CLAUDE.md", "ADR-0175"),
        ("skills/s/SKILL.md", "ADR-0175"),
        ("scripts/a.sh", "ADR-0175"),
        ("commands/c.md", "source"),
    ] {
        write(&src.join("claude").join(rel), text);
    }
    assert!(home.sync(Some(&src)).status.success());
    // ユーザーが手で直した commands は残す
    write(&home.dest("commands/c.md"), "user");
    // 同じサイズで内容だけ変える
    for (rel, text) in [
        ("CLAUDE.md", "ADR-NNNN"),
        ("skills/s/SKILL.md", "ADR-NNNN"),
        ("scripts/a.sh", "ADR-NNNN"),
        ("commands/c.md", "change"),
    ] {
        write(&src.join("claude").join(rel), text);
    }
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "ADR-NNNN");
    assert_eq!(read(&home.dest("skills/s/SKILL.md")), "ADR-NNNN");
    assert_eq!(read(&home.dest("scripts/a.sh")), "ADR-NNNN");
    assert_eq!(read(&home.dest("commands/c.md")), "user");
}

const MANIFEST: &str = ".claude-sync-manifest";

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn removes_only_files_the_previous_sync_delivered_and_the_source_dropped() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/scripts/a.sh"), "a");
    write(&src.join("claude/scripts/old.sh"), "old");
    write(&src.join("claude/skills/s/SKILL.md"), "s");
    write(&src.join("claude/skills/gone/SKILL.md"), "gone");
    assert!(home.sync(Some(&src)).status.success());
    write(&home.dest("scripts/mine.sh"), "mine");
    std::fs::remove_file(src.join("claude/scripts/old.sh")).unwrap();
    std::fs::remove_dir_all(src.join("claude/skills/gone")).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!home.dest("scripts/old.sh").exists());
    assert!(
        !home.dest("skills/gone").exists(),
        "空になったディレクトリも消す"
    );
    assert_eq!(read(&home.dest("scripts/a.sh")), "a");
    assert_eq!(read(&home.dest("scripts/mine.sh")), "mine");
    assert_eq!(read(&home.dest("skills/s/SKILL.md")), "s");
}

#[test]
fn first_sync_without_a_manifest_deletes_nothing_and_writes_one() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/scripts/a.sh"), "a");
    write(&home.dest("scripts/old.sh"), "old");
    assert!(home.sync(Some(&src)).status.success());
    assert_eq!(read(&home.dest("scripts/old.sh")), "old");
    assert_eq!(read(&home.dest(MANIFEST)), "scripts/a.sh\n");
}

#[test]
fn does_not_delete_commands_or_paths_outside_skills_and_scripts() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/scripts/a.sh"), "a");
    write(&home.dest("commands/c.md"), "c");
    write(&home.dest("settings.json"), "{}");
    write(&home.0.join("outside.txt"), "outside");
    write(
        &home.dest(MANIFEST),
        "commands/c.md\nsettings.json\n../../outside.txt\n/etc/passwd\nscripts/../settings.json\n",
    );
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("commands/c.md")), "c");
    assert_eq!(read(&home.dest("settings.json")), "{}");
    assert_eq!(read(&home.0.join("outside.txt")), "outside");
}

#[cfg(unix)]
#[test]
fn does_not_follow_symlinks_when_removing() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/scripts/a.sh"), "a");
    write(&home.0.join("outside/x.txt"), "outside");
    // 一覧の親ディレクトリが、外を指す symlink
    std::fs::create_dir_all(home.dest("")).unwrap();
    symlink_dir(&home.0.join("outside"), &home.dest("skills"));
    write(&home.dest(MANIFEST), "skills/x.txt\nscripts/link\n");
    // 一覧の項目そのものが symlink なら、リンクだけを消して行き先は残す
    std::fs::create_dir_all(home.dest("scripts")).unwrap();
    symlink_dir(&home.0.join("outside"), &home.dest("scripts/link"));
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.0.join("outside/x.txt")), "outside");
    assert!(std::fs::symlink_metadata(home.dest("scripts/link")).is_err());
}

#[test]
fn keeps_files_the_source_does_not_have() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/skills/s/SKILL.md"), "s");
    write(&home.dest("skills/mine/SKILL.md"), "mine");
    assert!(home.sync(Some(&src)).status.success());
    assert_eq!(read(&home.dest("skills/mine/SKILL.md")), "mine");
}

#[cfg(unix)]
#[test]
fn keeps_the_executable_bit_and_makes_read_only_copies_writable() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let src = home.0.join("src");
    let script = src.join("claude/scripts/run.sh");
    write(&script, "#!/bin/sh\n");
    // nix store のソースは読むだけ
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    let mode = std::fs::metadata(home.dest("scripts/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o700, 0o700, "{mode:o}");
    // 読むだけのコピーの上にも、次のバージョンを書ける
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    write(&script, "#!/bin/sh\necho v2\n");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    assert_eq!(read(&home.dest("scripts/run.sh")), "#!/bin/sh\necho v2\n");
}

#[test]
fn without_arguments_syncs_the_harness_clone_not_nixfiles() {
    let home = Home::new();
    write(&home.clone_dir().join("claude/CLAUDE.md"), "harness");
    write(
        &home.home().join("nix/nixfiles/.claude/CLAUDE.md"),
        "nixfiles project",
    );
    home.sync_default();
    assert_eq!(read(&home.dest("CLAUDE.md")), "harness");
}

#[test]
fn without_arguments_pulls_the_clone_first() {
    let home = Home::new();
    let other = clones(&home);
    advance(&home, &other, "v2");
    let out = home.sync(None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("📥 "));
    assert_eq!(read(&home.dest("CLAUDE.md")), "v2");
}

#[test]
fn without_arguments_stops_off_the_default_branch_or_with_drafts() {
    let home = Home::new();
    let _other = clones(&home);
    home.sync_default();
    let clone = home.clone_dir();
    let clone_path = clone.display().to_string();
    home.git(&clone, &["switch", "-qc", "feat/x"]);
    home.stops("別のセッションがこのブランチで作業中かもしれない");
    home.git(&clone, &["switch", "-q", "--detach", "main"]);
    home.stops("別のセッションがこのブランチで作業中かもしれない");
    home.git(&clone, &["switch", "-q", "main"]);
    write(&clone.join("claude/CLAUDE.md"), "draft");
    home.stops(&format!("claude-sync {clone_path}"));
    home.git(&clone, &["restore", "claude/CLAUDE.md"]);
    // 同期しない場所の書きかけでは止めない
    write(&clone.join("claude/notes.txt"), "memo");
    home.sync_default();
    std::fs::remove_file(clone.join("claude/notes.txt")).unwrap();
    // 同期する場所の、追跡していない新しいファイルでは止める
    write(&clone.join("claude/skills/new/SKILL.md"), "wip");
    home.stops(&format!("claude-sync {clone_path}"));
}

#[test]
fn with_a_path_syncs_the_current_contents_without_pulling() {
    let home = Home::new();
    let other = clones(&home);
    let clone = home.clone_dir();
    write(&clone.join("claude/CLAUDE.md"), "draft");
    advance(&home, &other, "v3");
    let out = home.sync(Some(&clone));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "draft");
}

#[test]
fn without_arguments_stops_when_the_clone_cannot_pull() {
    let home = Home::new();
    let other = clones(&home);
    home.sync_default();
    advance(&home, &other, "v2");
    let clone = home.clone_dir();
    write(&clone.join("claude/CLAUDE.md"), "local");
    home.git(&clone, &["commit", "-qam", "docs: local"]);
    home.stops(&format!("claude-sync {}", clone.display()));
}

#[test]
fn the_default_branch_comes_from_origin_head() {
    let home = Home::new();
    let origin = home.0.join("origin2.git");
    home.git(
        &home.0,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "trunk",
            origin.to_str().unwrap(),
        ],
    );
    let seed = home.0.join("seed");
    home.git(
        &home.0,
        &["init", "-q", "-b", "trunk", seed.to_str().unwrap()],
    );
    home.git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    advance(&home, &seed, "trunk1");
    let clone = home.clone_dir();
    std::fs::create_dir_all(clone.parent().unwrap()).unwrap();
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    home.sync_default();
    assert_eq!(read(&home.dest("CLAUDE.md")), "trunk1");
    home.git(&clone, &["switch", "-qc", "main"]);
    home.stops("trunk を別の worktree で開いて");
}

#[test]
fn an_inherited_git_dir_does_not_redirect_the_default_clone() {
    let home = Home::new();
    let other = clones(&home);
    let elsewhere = home.0.join("elsewhere");
    home.git(&home.0, &["init", "-q", elsewhere.to_str().unwrap()]);
    home.git(
        &elsewhere,
        &["commit", "-q", "--allow-empty", "-m", "chore: init"],
    );
    advance(&home, &other, "v4");
    let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
    home.env(&mut command);
    let out = command
        .arg("sync")
        .env("GIT_DIR", elsewhere.join(".git"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "v4");
}

#[test]
fn a_default_place_that_is_not_a_clone_is_synced_as_is() {
    let home = Home::new();
    // 親のリポジトリの中の、git でないディレクトリ
    home.git(&home.home(), &["init", "-q", "nix"]);
    write(&home.clone_dir().join("claude/CLAUDE.md"), "plain copy");
    home.sync_default();
    assert_eq!(read(&home.dest("CLAUDE.md")), "plain copy");
}

#[test]
fn a_missing_source_is_an_error() {
    let home = Home::new();
    let out = home.sync(Some(&home.0.join("missing")));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("ソースが見つかりません"));
}

#[test]
fn a_source_with_only_the_dotted_directory_is_an_error() {
    // 配布元は claude/。.claude はそのリポジトリのプロジェクトの設定で、配布しない
    let home = Home::new();
    let src = home.0.join("project");
    write(&src.join(".claude/CLAUDE.md"), "project");
    let out = home.sync(Some(&src));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("ソースが見つかりません"));
    assert!(!home.dest("CLAUDE.md").exists());
}

#[test]
fn an_empty_argument_means_the_default_clone() {
    // 空の変数を渡したとき（claude-sync "$REPO"）に、今のディレクトリの claude を同期しない
    let home = Home::new();
    write(&home.clone_dir().join("claude/CLAUDE.md"), "harness");
    write(&home.0.join("claude/CLAUDE.md"), "cwd project");
    let out = home.sync(Some(Path::new("")));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "harness");
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_copied_as_links() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/skills/s/SKILL.md"), "s");
    std::os::unix::fs::symlink("s", src.join("claude/skills/alias")).unwrap();
    // 親を指すリンクで止まらない
    std::os::unix::fs::symlink("..", src.join("claude/skills/s/up")).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    let link = home.dest("skills/alias");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("s"));
}

#[cfg(unix)]
#[test]
fn files_only_in_the_destination_become_writable() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/skills/s/SKILL.md"), "s");
    let old = home.dest("skills/old/SKILL.md");
    write(&old, "old");
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    let mode = std::fs::metadata(&old).unwrap().permissions().mode();
    assert_eq!(mode & 0o200, 0o200, "{mode:o}");
}

#[cfg(unix)]
#[test]
fn a_mode_change_alone_reaches_the_destination() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let src = home.0.join("src");
    let script = src.join("claude/scripts/run.sh");
    write(&script, "#!/bin/sh\n");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    // 内容を変えずに実行の bit だけを追加する（rsync -a は mode も合わせる）
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    let mode = std::fs::metadata(home.dest("scripts/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
}

#[cfg(unix)]
#[test]
fn a_symlink_in_the_destination_is_replaced_not_written_through() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/skills/foo/SKILL.md"), "harness");
    write(&src.join("claude/skills/ref.md"), "file");
    // ユーザーの作業の場所を指すリンクと、ファイルと同じ内容のファイルを指すリンク
    let work = home.0.join("work");
    write(&work.join("SKILL.md"), "mine");
    write(&home.0.join("same.md"), "file");
    std::fs::create_dir_all(home.dest("skills")).unwrap();
    std::os::unix::fs::symlink(&work, home.dest("skills/foo")).unwrap();
    std::os::unix::fs::symlink(home.0.join("same.md"), home.dest("skills/ref.md")).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    assert_eq!(read(&work.join("SKILL.md")), "mine");
    for rel in ["skills/foo", "skills/ref.md"] {
        let kind = std::fs::symlink_metadata(home.dest(rel))
            .unwrap()
            .file_type();
        assert!(!kind.is_symlink(), "{rel}");
    }
    assert_eq!(read(&home.dest("skills/foo/SKILL.md")), "harness");
}

#[test]
fn a_file_and_a_directory_can_swap_places() {
    // ソースで、ファイルがディレクトリになり、ディレクトリ（空）がファイルになる（rsync -a は入れ替えた）
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/skills/foo"), "file");
    std::fs::create_dir_all(src.join("claude/skills/bar")).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    std::fs::remove_file(src.join("claude/skills/foo")).unwrap();
    write(&src.join("claude/skills/foo/SKILL.md"), "dir");
    std::fs::remove_dir(src.join("claude/skills/bar")).unwrap();
    write(&src.join("claude/skills/bar"), "file");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("skills/foo/SKILL.md")), "dir");
    assert_eq!(read(&home.dest("skills/bar")), "file");
}

#[cfg(unix)]
#[test]
fn top_level_places_are_followed_as_rsync_with_a_trailing_slash() {
    // ソースの skills が別の場所を指すリンクなら内容を、~/.claude の skills がユーザーの場所を指すリンクなら
    // その中に同期する（rsync -a "$SRC/skills/" "$DEST/skills/"）
    let home = Home::new();
    let src = home.0.join("src");
    write(&home.0.join("shared/s/SKILL.md"), "shared");
    std::fs::create_dir_all(src.join("claude")).unwrap();
    std::os::unix::fs::symlink(home.0.join("shared"), src.join("claude/skills")).unwrap();
    let mine = home.0.join("mine");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::create_dir_all(home.dest("")).unwrap();
    std::os::unix::fs::symlink(&mine, home.dest("skills")).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        std::fs::symlink_metadata(home.dest("skills"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read(&mine.join("s/SKILL.md")), "shared");
}

#[cfg(unix)]
#[test]
fn a_directory_that_became_a_link_is_replaced() {
    let home = Home::new();
    let src = home.0.join("src");
    std::fs::create_dir_all(src.join("claude/skills/s/ref")).unwrap();
    write(&src.join("claude/skills/s/SKILL.md"), "s");
    assert!(home.sync(Some(&src)).status.success());
    std::fs::remove_dir(src.join("claude/skills/s/ref")).unwrap();
    std::os::unix::fs::symlink("SKILL.md", src.join("claude/skills/s/ref")).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        std::fs::symlink_metadata(home.dest("skills/s/ref"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[cfg(unix)]
#[test]
fn places_the_source_lacks_become_writable_too() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "x");
    let old = home.dest("commands/old.md");
    write(&old, "old");
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(home.sync(Some(&src)).status.success());
    let mode = std::fs::metadata(&old).unwrap().permissions().mode();
    assert_eq!(mode & 0o200, 0o200, "{mode:o}");
}

#[test]
fn help_prints_the_usage() {
    let home = Home::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
    home.env(&mut command);
    let out = command.args(["sync", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage: claude-setup sync"));
}

#[test]
fn a_git_that_cannot_start_is_shown() {
    let home = Home::new();
    write(&home.clone_dir().join("claude/CLAUDE.md"), "x");
    std::fs::create_dir_all(home.clone_dir().join(".git")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
    home.env(&mut command);
    let out = command.arg("sync").env("PATH", "").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("git を起動できません"),
        "{}",
        stderr(&out)
    );
}

impl Home {
    /// ホームの下の、markdownlint が読む設定の配置先（ADR-0093）
    fn markdownlint_config(&self) -> PathBuf {
        self.home().join(".config/markdownlint/config")
    }
}

#[test]
fn delivers_the_markdownlint_config_outside_claude() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "x");
    write(&src.join("config/markdownlint/config"), "{\"v\": 1}");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.markdownlint_config()), "{\"v\": 1}");
    // ユーザーが手で直した設定も、同じサイズの変更も、ソースが正として上書きする
    write(&home.markdownlint_config(), "{\"v\": 9}");
    write(&src.join("config/markdownlint/config"), "{\"v\": 2}");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.markdownlint_config()), "{\"v\": 2}");
}

#[test]
fn does_not_create_the_markdownlint_config_without_a_source() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "x");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!home.markdownlint_config().exists());
    // ユーザーの既存の設定は、ソースが無ければ触らない
    write(&home.markdownlint_config(), "mine");
    assert!(home.sync(Some(&src)).status.success());
    assert_eq!(read(&home.markdownlint_config()), "mine");
}

#[cfg(unix)]
#[test]
fn replaces_a_symlinked_markdownlint_config_without_writing_through() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "x");
    write(&src.join("config/markdownlint/config"), "new");
    // home-manager が置いていた store への symlink（読むだけの先）を、辿って書かない
    let target = home.0.join("store/config");
    write(&target, "old");
    std::fs::create_dir_all(home.markdownlint_config().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, home.markdownlint_config()).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        !std::fs::symlink_metadata(home.markdownlint_config())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read(&home.markdownlint_config()), "new");
    assert_eq!(read(&target), "old");
}

#[test]
fn without_arguments_stops_on_a_draft_of_the_markdownlint_source() {
    let home = Home::new();
    let _other = clones(&home);
    home.sync_default();
    let clone = home.clone_dir();
    write(&clone.join("config/markdownlint/config"), "draft");
    home.stops(&format!("claude-sync {}", clone.display()));
}

impl Home {
    /// ホームの下の、ja-terms が読む共通の辞書の配置先（ADR-0097）
    fn ja_terms_dictionary(&self) -> PathBuf {
        self.home().join(".config/ja-terms/prh.yml")
    }
}

#[test]
fn delivers_the_ja_terms_dictionary_outside_claude() {
    // 規則を追加した辞書を sync だけで再配布すれば、ビルドし直さない ja-terms がそれを読む
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "x");
    write(
        &src.join("crates/ja-terms/prh.yml"),
        "version: 1\nrules: []\n",
    );
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.ja_terms_dictionary()), "version: 1\nrules: []\n");
    let added = "version: 1\nrules:\n  - expected: ほげ\n    pattern: ふがふが\n";
    write(&src.join("crates/ja-terms/prh.yml"), added);
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.ja_terms_dictionary()), added);
}

#[test]
fn without_arguments_stops_on_a_draft_of_the_ja_terms_dictionary() {
    let home = Home::new();
    let _other = clones(&home);
    home.sync_default();
    let clone = home.clone_dir();
    write(&clone.join("crates/ja-terms/prh.yml"), "draft");
    home.stops(&format!("claude-sync {}", clone.display()));
}

impl Home {
    /// `claude-setup sync <args>...`
    fn sync_args(&self, args: &[&std::ffi::OsStr]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
        self.env(&mut command);
        command
            .arg("sync")
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

/// 共通のハーネスのソース（CLAUDE.md、skills、scripts）と、環境の層（同じ形）を作る
fn common_and_site(home: &Home) -> (PathBuf, PathBuf) {
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    write(&src.join("claude/skills/s/SKILL.md"), "common skill");
    write(&src.join("claude/scripts/a.sh"), "common script");
    let site = home.0.join("site");
    write(&site.join("claude/CLAUDE.md"), "# site\n");
    write(&site.join("claude/skills/run/SKILL.md"), "site skill");
    write(&site.join("claude/scripts/run.sh"), "site script");
    (src, site)
}

#[test]
fn a_site_is_layered_over_the_common_harness() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    // 層の CLAUDE.md は共通の CLAUDE.md の後ろにつながる
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n\n# site\n");
    assert_eq!(read(&home.dest("skills/s/SKILL.md")), "common skill");
    assert_eq!(read(&home.dest("skills/run/SKILL.md")), "site skill");
    assert_eq!(read(&home.dest("scripts/a.sh")), "common script");
    assert_eq!(read(&home.dest("scripts/run.sh")), "site script");
    let manifest = read(&home.dest(MANIFEST));
    assert!(manifest.contains("skills/run/SKILL.md\n"), "{manifest}");
    assert!(manifest.contains("scripts/run.sh\n"), "{manifest}");
}

#[test]
fn a_site_file_at_the_path_of_a_common_file_stops_before_changing_anything() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    assert!(home.sync(Some(&src)).status.success());
    write(&src.join("claude/CLAUDE.md"), "# common v2\n");
    write(&site.join("claude/skills/s/SKILL.md"), "site copy of s");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("skills/s/SKILL.md"),
        "{}",
        stderr(&out)
    );
    // 共通の分も置かずに止める（層を黙って除外した状態を残さない）
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n");
    assert_eq!(read(&home.dest("skills/s/SKILL.md")), "common skill");
}

#[test]
fn the_site_is_remembered_and_no_site_forgets_it() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    // 層を渡さない次の同期（home-manager の activation など）も、記録した層を重ねる
    write(&site.join("claude/CLAUDE.md"), "# site v2\n");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n\n# site v2\n");
    assert_eq!(read(&home.dest("scripts/run.sh")), "site script");
    // --no-site は記録を消し、層から配布したファイルも消す
    let out = home.sync_args(&[src.as_os_str(), "--no-site".as_ref()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n");
    assert!(!home.dest("scripts/run.sh").exists());
    assert!(!home.dest("skills/run/SKILL.md").exists());
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n");
}

#[test]
fn files_the_site_dropped_are_removed() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    std::fs::remove_file(site.join("claude/scripts/run.sh")).unwrap();
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!home.dest("scripts/run.sh").exists());
    assert_eq!(read(&home.dest("skills/run/SKILL.md")), "site skill");
}

#[test]
fn a_remembered_site_that_is_gone_stops() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    std::fs::remove_dir_all(&site).unwrap();
    let out = home.sync(Some(&src));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("--no-site"), "{}", stderr(&out));
    assert_eq!(read(&home.dest("CLAUDE.md")), "# common\n\n# site\n");
}

#[test]
fn without_arguments_pulls_the_remembered_site_clone_too() {
    let home = Home::new();
    let _other = clones(&home);
    // 層の origin と、それを clone した層と、origin を進めるもう 1 つの clone
    let origin = home.0.join("site-origin.git");
    home.git(&home.0, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    let site = home.0.join("site");
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            site.to_str().unwrap(),
        ],
    );
    write(&site.join("claude/scripts/run.sh"), "v1");
    home.git(&site, &["add", "."]);
    home.git(&site, &["commit", "-qm", "v1"]);
    home.git(&site, &["push", "-q", "origin", "HEAD"]);
    // 空の origin から clone したので origin/HEAD が無い。内容のある origin の clone と同じ状態にする
    home.git(&site, &["remote", "set-head", "origin", "-a"]);
    let out = home.sync_args(&["--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let other = home.0.join("site-other");
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    write(&other.join("claude/scripts/run.sh"), "v2");
    home.git(&other, &["commit", "-qam", "v2"]);
    home.git(&other, &["push", "-q", "origin", "HEAD"]);
    home.sync_default();
    assert_eq!(read(&home.dest("scripts/run.sh")), "v2");
}

#[test]
fn a_site_file_where_common_has_a_directory_or_the_reverse_stops() {
    for (common_rel, site_rel) in [
        ("claude/scripts/lib/x.sh", "claude/scripts/lib"),
        ("claude/scripts/a.sh", "claude/scripts/a.sh/x"),
    ] {
        let home = Home::new();
        let (src, site) = common_and_site(&home);
        write(&src.join(common_rel), "common");
        write(&site.join(site_rel), "site");
        let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
        assert_eq!(out.status.code(), Some(1), "{site_rel}: {}", stderr(&out));
        assert!(!home.dest("CLAUDE.md").exists(), "{site_rel}");
    }
}

#[test]
fn a_site_path_that_differs_only_in_case_stops() {
    // Windows と macOS のファイルシステムは大文字と小文字を区別せず、同じファイルになる
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    write(&site.join("claude/skills/S/SKILL.md"), "site");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("skills/S/SKILL.md"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_unreadable_common_claude_md_stops_instead_of_dropping_the_common_rules() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    std::fs::write(src.join("claude/CLAUDE.md"), [0xff, 0xfe, b'x']).unwrap();
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!home.dest("CLAUDE.md").exists());
}

/// 層の origin と、それを clone して記録した層
fn site_clone(home: &Home) -> PathBuf {
    let origin = home.0.join("site-origin.git");
    home.git(&home.0, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    let site = home.0.join("site");
    home.git(
        &home.0,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            site.to_str().unwrap(),
        ],
    );
    write(&site.join("claude/scripts/run.sh"), "v1");
    home.git(&site, &["add", "."]);
    home.git(&site, &["commit", "-qm", "v1"]);
    home.git(&site, &["push", "-q", "origin", "HEAD"]);
    // 空の origin から clone したので origin/HEAD が無い。内容のある origin の clone と同じ状態にする
    home.git(&site, &["remote", "set-head", "origin", "-a"]);
    let out = home.sync_args(&["--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    site
}

#[test]
fn without_arguments_a_draft_the_site_does_not_deliver_does_not_stop() {
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(&site.join("claude/commands/draft.md"), "draft");
    home.sync_default();
}

#[test]
fn a_draft_of_the_site_settings_is_not_applied() {
    // 記録した層の clone は origin の既定のブランチのコミットから配布するので、書きかけの settings は settings.json に入らない
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(
        &site.join("claude-settings.json"),
        r#"{"permissions": {"allow": ["Bash(draft:*)"]}}"#,
    );
    home.sync_default();
    let out = home.settings(r#"{"permissions": {"allow": ["Read"]}}"#);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!read(&home.dest("settings.json")).contains("draft"));
}

#[test]
fn a_site_file_inside_a_common_skill_directory_stops() {
    // 層が共通のスキルのディレクトリにファイルを加えると、共通のスキルの内容が変わる
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    write(&site.join("claude/skills/s/extra.md"), "site");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("skills/s"), "{}", stderr(&out));
}

#[test]
fn with_a_source_a_draft_in_the_remembered_site_clone_is_not_delivered() {
    // home-manager の activation（ソースを渡す同期）は、層の clone で作業中でも止まらず、コミット済みの層を配布する
    let home = Home::new();
    let _other = clones(&home);
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let site = site_clone(&home);
    write(&site.join("claude/scripts/run.sh"), "draft");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
}

#[test]
fn a_site_clone_on_another_branch_delivers_its_origin_default_branch() {
    let home = Home::new();
    let _other = clones(&home);
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let site = site_clone(&home);
    home.git(&site, &["switch", "-q", "-c", "feat/x"]);
    write(&site.join("claude/scripts/run.sh"), "feature");
    home.git(&site, &["commit", "-qam", "feature"]);
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
}

#[test]
fn changing_the_site_says_to_run_settings_again() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    for args in [
        vec![src.as_os_str(), "--site".as_ref(), site.as_os_str()],
        vec![src.as_os_str(), "--no-site".as_ref()],
    ] {
        let out = home.sync_args(&args);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("claude-setup settings"),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn an_unpushed_commit_in_the_site_clone_is_not_delivered() {
    // 配布するのは origin の既定のブランチ（レビューしてマージしたもの）
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(&site.join("claude/scripts/run.sh"), "unpushed");
    home.git(&site, &["commit", "-qam", "unpushed"]);
    home.sync_default();
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
}

#[cfg(unix)]
#[test]
fn a_site_in_the_nix_store_is_not_recorded() {
    // activation に store の層を渡すと、clone の記録を上書きし、GC の後に同期が止まる
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let out = home.sync_args(&[
        src.as_os_str(),
        "--site".as_ref(),
        "/nix/store/0000-site".as_ref(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("/nix/store"), "{}", stderr(&out));
}

impl Home {
    /// `claude-setup settings --static <statics>`
    fn settings(&self, statics: &str) -> Output {
        let path = self.0.join("static.json");
        std::fs::write(&path, statics).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_claude-setup"));
        self.env(&mut command);
        command
            .arg("settings")
            .arg("--static")
            .arg(&path)
            .output()
            .unwrap()
    }
}

#[test]
fn a_site_skill_already_in_claude_that_sync_did_not_deliver_stops() {
    // ユーザーが置いたスキルか、Nix の外部のスキルを、層が黙って上書きしない
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    write(&home.dest("skills/run/SKILL.md"), "user skill");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("skills/run"), "{}", stderr(&out));
    assert_eq!(read(&home.dest("skills/run/SKILL.md")), "user skill");
}

#[test]
fn a_site_skill_the_last_sync_delivered_is_updated() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    write(&site.join("claude/skills/run/SKILL.md"), "site skill v2");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("skills/run/SKILL.md")), "site skill v2");
}

#[test]
fn an_empty_or_flag_like_site_value_is_a_usage_error() {
    let home = Home::new();
    let (src, _site) = common_and_site(&home);
    for value in ["", "--no-site"] {
        let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), value.as_ref()]);
        assert_eq!(out.status.code(), Some(2), "{value:?}: {}", stderr(&out));
    }
}

#[cfg(unix)]
#[test]
fn a_link_into_the_nix_store_is_not_recorded_as_a_site() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let link = home.0.join("result");
    std::os::unix::fs::symlink("/nix/store/0000-site", &link).unwrap();
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), link.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("/nix/store"), "{}", stderr(&out));
}

#[test]
fn try_site_delivers_a_working_tree_once_without_changing_the_record() {
    // 書きかけの層の worktree を試しても、記録した clone は変わらない（worktree を消した後も同期が止まらない）
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    let trial = home.0.join("site-trial");
    write(&trial.join("claude/scripts/run.sh"), "trial");
    let out = home.sync_args(&["--try-site".as_ref(), trial.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("scripts/run.sh")), "trial");
    std::fs::remove_dir_all(&trial).unwrap();
    home.sync_default();
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
    assert!(read(&home.dest(".claude-sync-site")).contains(&site.display().to_string()));
}

#[test]
fn a_layer_repository_without_origin_is_delivered_from_its_working_tree() {
    let home = Home::new();
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let site = home.0.join("site");
    write(&site.join("claude/scripts/run.sh"), "local");
    home.git(&home.0, &["init", "-q", site.to_str().unwrap()]);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    write(&site.join("claude/scripts/run.sh"), "local v2");
    let out = home.sync(Some(&src));
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(read(&home.dest("scripts/run.sh")), "local v2");
}

#[test]
fn a_site_clone_without_origin_head_stops_instead_of_guessing_main() {
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    home.git(&site, &["remote", "set-head", "origin", "-d"]);
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let out = home.sync(Some(&src));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("set-head"), "{}", stderr(&out));
}

#[test]
fn only_claude_and_the_settings_of_a_site_clone_are_copied() {
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(&site.join("docs/big.md"), "not delivered");
    write(&site.join("claude-settings.json"), "{}");
    home.git(&site, &["add", "."]);
    home.git(&site, &["commit", "-qm", "docs"]);
    home.git(&site, &["push", "-q", "origin", "HEAD"]);
    home.sync_default();
    let snapshot = home.dest(".claude-sync-site-snapshot");
    assert!(snapshot.join("claude/scripts/run.sh").is_file());
    assert!(snapshot.join("claude-settings.json").is_file());
    assert!(!snapshot.join("docs").exists());
}

#[test]
fn a_failed_sync_leaves_no_working_copy_of_the_site() {
    // 作業のディレクトリは実行ごとの名前なので、失敗した同期が残すと次の同期は消さず、たまり続ける
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    write(&site.join("claude/skills/s/extra.md"), "overlap");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let left: Vec<String> = std::fs::read_dir(home.dest(""))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".claude-sync-site-snapshot"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn try_site_does_not_replace_the_copy_that_settings_reads() {
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(
        &site.join("claude-settings.json"),
        r#"{"permissions": {"allow": ["Bash(recorded:*)"]}}"#,
    );
    home.git(&site, &["add", "."]);
    home.git(&site, &["commit", "-qm", "settings"]);
    home.git(&site, &["push", "-q", "origin", "HEAD"]);
    home.sync_default();
    let trial = home.0.join("site-trial");
    write(&trial.join("claude/scripts/run.sh"), "trial");
    write(
        &trial.join("claude-settings.json"),
        r#"{"permissions": {"allow": ["Bash(trial:*)"]}}"#,
    );
    let out = home.sync_args(&["--try-site".as_ref(), trial.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = home.settings(r#"{"permissions": {"allow": ["Read"]}}"#);
    assert!(out.status.success(), "{}", stderr(&out));
    let settings = read(&home.dest("settings.json"));
    assert!(settings.contains("Bash(recorded:*)"), "{settings}");
    assert!(!settings.contains("trial"), "{settings}");
}

#[test]
fn a_local_branch_named_like_the_origin_branch_is_not_exported() {
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    home.git(&site, &["switch", "-q", "-c", "origin/main"]);
    write(&site.join("claude/scripts/run.sh"), "local branch");
    home.git(&site, &["commit", "-qam", "local"]);
    home.sync_default();
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
}

#[test]
fn a_recorded_layer_whose_git_fails_stops_instead_of_delivering_its_working_tree() {
    // safe.directory の拒否や壊れた .git で git が失敗したとき、origin が無いとみなして書きかけを配布しない
    let home = Home::new();
    let _other = clones(&home);
    let site = site_clone(&home);
    write(&site.join("claude/scripts/run.sh"), "draft");
    std::fs::rename(site.join(".git"), home.0.join("site-git")).unwrap();
    write(&site.join(".git"), "gitdir: /nonexistent\n");
    let src = home.0.join("src");
    write(&src.join("claude/CLAUDE.md"), "# common\n");
    let out = home.sync(Some(&src));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("git で読めません"),
        "{}",
        stderr(&out)
    );
    assert_eq!(read(&home.dest("scripts/run.sh")), "v1");
}

#[test]
fn an_unreadable_site_record_stops_instead_of_dropping_the_layer() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert!(out.status.success(), "{}", stderr(&out));
    // 記録をディレクトリにして、NotFound でない理由で読めなくする
    std::fs::remove_file(home.dest(".claude-sync-site")).unwrap();
    std::fs::create_dir_all(home.dest(".claude-sync-site")).unwrap();
    let out = home.sync(Some(&src));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(read(&home.dest("scripts/run.sh")), "site script");
}

#[test]
fn a_site_skill_whose_name_differs_only_in_case_from_an_unowned_one_stops() {
    let home = Home::new();
    let (src, site) = common_and_site(&home);
    write(&home.dest("skills/RUN/SKILL.md"), "user skill");
    let out = home.sync_args(&[src.as_os_str(), "--site".as_ref(), site.as_os_str()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(read(&home.dest("skills/RUN/SKILL.md")), "user skill");
}
