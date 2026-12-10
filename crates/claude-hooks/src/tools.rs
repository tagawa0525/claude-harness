//! hook が呼ぶハーネスの外のコマンド（ja-terms、commit-refs、git hook の gitleaks）の見つけ方（ADR-0085、ADR-0086、ADR-0114）。
//! PreToolUse の block-secret-commit は PATH の gitleaks を使う（crate::rules::block_secret_commit）

use std::path::{Path, PathBuf};

/// var の環境変数のパスが先（空の値はパスでない）。Nix では package.nix のラッパーが store のパスを固定する（hook は
/// Claude Code やユーザーの端末の git が起動するので、ユーザーの PATH に頼らない）。無ければ、claude-hooks の隣の name
/// （`scripts/install.sh` が `cargo install --root ~/.claude` で ~/.claude/bin に入れ、Linux の gitleaks は link を置く。README の
/// 「Nix を使わずに入れる」）。隣にも無ければ、Windows は name で起動する（Windows の起動は、PATH の前に claude-hooks の
/// ディレクトリとシステムのディレクトリを探す）。Linux で隣にも無いのは cargo で直接ビルドしたもので、None を返す
/// （PATH の別のバージョンで判定しない）。None のときの扱いは呼び出し元が決める
pub fn find(var: &str, name: &str) -> Option<String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| sibling_of(dir, name)))
        .filter(|path| path.is_file());
    from(std::env::var(var).ok(), sibling, cfg!(windows), name)
}

fn sibling_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn from(
    env: Option<String>,
    sibling: Option<PathBuf>,
    windows: bool,
    name: &str,
) -> Option<String> {
    env.filter(|path| !path.is_empty())
        .or_else(|| sibling.map(|path| path.to_string_lossy().into_owned()))
        .or_else(|| windows.then(|| name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{from, sibling_of};
    use std::path::{Path, PathBuf};

    #[test]
    fn the_wrapped_path_comes_first_and_windows_falls_back_to_the_name() {
        // Nix の包む側が渡すパスが先。無ければ、Windows は名前（claude-hooks の隣か PATH）
        assert_eq!(
            from(
                Some("/nix/store/x/bin/ja-terms".to_string()),
                Some(PathBuf::from("/home/u/.claude/bin/ja-terms")),
                true,
                "ja-terms"
            ),
            Some("/nix/store/x/bin/ja-terms".to_string())
        );
        assert_eq!(
            from(None, None, true, "ja-terms"),
            Some("ja-terms".to_string())
        );
        assert_eq!(from(None, None, false, "ja-terms"), None);
        // 空の値はパスでない（HOME と同じ）
        assert_eq!(
            from(Some(String::new()), None, true, "commit-refs"),
            Some("commit-refs".to_string())
        );
        assert_eq!(from(Some(String::new()), None, false, "commit-refs"), None);
    }

    #[test]
    fn without_the_wrapper_the_file_next_to_claude_hooks_is_used_on_every_os() {
        // scripts/install.sh で入れた機械は、Nix のラッパーが無く、隣に入れたものを使う
        let next = PathBuf::from("/home/u/.claude/bin/ja-terms");
        for windows in [false, true] {
            assert_eq!(
                from(None, Some(next.clone()), windows, "ja-terms"),
                Some(next.to_string_lossy().into_owned())
            );
            assert_eq!(
                from(Some(String::new()), Some(next.clone()), windows, "ja-terms"),
                Some(next.to_string_lossy().into_owned())
            );
        }
    }

    #[test]
    fn the_file_next_to_claude_hooks_has_the_exe_suffix_of_the_os() {
        let path = sibling_of(Path::new("bin"), "gitleaks");
        assert_eq!(
            path,
            Path::new("bin").join(format!("gitleaks{}", std::env::consts::EXE_SUFFIX))
        );
    }
}
