//! git の呼び出し。PATH の git を使う（テストは PATH を差し替えて挙動を作る）

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// `git <args>` を dir で実行する（input があれば標準入力に渡す）。dir が無いか git を起動できなければ None。
/// dir があるのに起動できない（PATH に git が無い、dir に入れない）のは環境の問題なので、理由をユーザーに
/// 見せる（[`crate::output::notice`]。理由はプロセスに 1 つの保存先に集まるので、結合テストで確かめる）。起動した後の失敗（入力を書けない、待てない）は、非 0 の終了と同じく呼ぶ側に任せる
pub fn run(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Option<Output> {
    run_os(dir, args, input)
}

/// [`run`] の引数を `OsStr` で受ける関数（UTF-8 でないパスを欠かさず git に渡す）
pub fn run_os<S: AsRef<OsStr>>(dir: &Path, args: &[S], input: Option<&[u8]>) -> Option<Output> {
    if not_a_directory(dir) {
        return None;
    }
    let mut child = match Command::new("git")
        .args(args.iter().map(AsRef::as_ref))
        .current_dir(dir)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            crate::output::notice(format!(
                "claude-hooks: git を起動できません（PATH に git が無いか、{} に入れません）: {e}",
                dir.display()
            ));
            return None;
        }
    };
    // 入力は別のスレッドで書く（書き終える前に git が出力でパイプを満たすと、互いに待って止まる）。
    // 書けなくても（git が先に終わった）、終了の状態は待って受ける
    let stdin = child.stdin.take();
    std::thread::scope(|scope| {
        if let (Some(input), Some(mut stdin)) = (input, stdin) {
            scope.spawn(move || {
                let _ = stdin.write_all(input);
            });
        }
        child.wait_with_output().ok()
    })
}

/// dir が無いか、ディレクトリでないか（git や gh を起動する前に見て、そのときは理由を出さずに判定をやめる）。
/// まだ無いディレクトリは、判定するコマンドが作る前の場所（mkdir の後の cd や -C）を指すことがある。
/// is_dir は読めない（親に入れない）ときも false なので使わない。入れないのは環境の問題なので、起動して理由を出す
pub fn not_a_directory(dir: &Path) -> bool {
    match std::fs::metadata(dir) {
        // 途中がファイルなら NotADirectory（ディレクトリでない場所）
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
        Ok(meta) => !meta.is_dir(),
    }
}

/// `git <args>` を dir で実行し、成功なら標準出力（末尾改行を除く）を返す。非 0 の終了と、[`run`] が
/// None を返すときは None
pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = run(dir, args, None)?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_string(),
    )
}

/// リモートのいずれかが GitHub（github.com か CLAUDE_HOOKS_GITHUB_HOSTS のホスト。[`crate::github`]）を指すか（PR フローの適用対象か）
pub fn has_github_remote(dir: &Path) -> bool {
    git(dir, &["remote", "-v"]).is_some_and(|s| crate::github::mentions(&s))
}

/// 他人のプロジェクトの fork（上流に PR を出す worktree）か。`upstream` リモートの有無で判定する。
/// commit-msg、pre-commit、pre-merge-commit の git hook（crate::git_hook）も使う
pub fn is_fork(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "upstream"]).is_some()
}

/// ローカルの hook（`<git の共通のディレクトリ>/hooks/<名前>`）。linked worktree でも共通の .git/hooks にある
/// （--git-path hooks/… は core.hooksPath、つまりグローバルの hook 自身を指すので使わない）。core.hooksPath を
/// 向けると git はローカルの hook を探さないので、git と同じ規則で探す: Unix は実行の bit のあるファイル、Windows は
/// 実行の bit が無く、ファイルがあれば hook とみなし、`<名前>.exe` も探す（Git for Windows の find_hook）。
/// commit-msg、post-rewrite、pre-commit、pre-merge-commit の git hook（crate::git_hook）と、commit-msg を先回りする
/// PreToolUse のルールが使う
pub fn local_hook(common: &Path, name: &str) -> Option<std::path::PathBuf> {
    let hooks = common.join("hooks");
    let mut candidates = vec![hooks.join(name)];
    if cfg!(windows) {
        candidates.push(hooks.join(format!("{name}.exe")));
    }
    candidates
        .into_iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && is_executable(&m)))
}

#[cfg(unix)]
fn is_executable(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    true
}

pub fn current_branch(dir: &Path) -> String {
    git(dir, &["branch", "--show-current"]).unwrap_or_default()
}

/// 既定ブランチ。新しいトピックのブランチの起点に使う ref（`origin/main` や `main`）。
/// origin/HEAD → origin/main → origin/master → main → master の最初にあるもの。
/// claude/scripts/worktree-add.sh と branch-topics.sh も同じ順で探す
pub fn default_branch(dir: &Path) -> Option<String> {
    if let Some(r) = git(
        dir,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        return Some(r);
    }
    [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ]
    .into_iter()
    .find(|r| git(dir, &["show-ref", "--verify", "--quiet", r]).is_some())
    .map(|r| {
        r.strip_prefix("refs/remotes/")
            .or_else(|| r.strip_prefix("refs/heads/"))
            .unwrap_or(r)
            .to_string()
    })
}

/// 既定ブランチの ref（`origin/main`）をローカルのブランチ名（`main`）にする
pub fn local_name(default_ref: &str) -> &str {
    default_ref.strip_prefix("origin/").unwrap_or(default_ref)
}
