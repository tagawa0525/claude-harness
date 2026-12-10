//! hook が呼ぶハーネスの外のコマンド（ja-terms、commit-refs、git hook の gitleaks）の見つけ方（ADR-0085、ADR-0086）。
//! PreToolUse の block-secret-commit は PATH の gitleaks を使う（crate::rules::block_secret_commit）

/// var の環境変数のパスが先（空の値はパスでない）。Linux では package.nix のラッパーが store のパスを固定する（hook は
/// Claude Code やユーザーの端末の git が起動するので、ユーザーの PATH に頼らない）。無ければ、Nix のラッパーの無い
/// Windows（`cargo install --root ~/.claude` で ~/.claude/bin に入れる。README の「Nix を使わずに入れる」）は name で起動する
/// （Windows の起動は、PATH の前に claude-hooks のディレクトリとシステムのディレクトリを探すので、隣に入れたものが先に
/// 見つかる）。Linux で環境変数が無いのは cargo で直接ビルドしたもので、None を返す（PATH の別のバージョンで判定
/// しない）。None のときの扱いは呼び出し元が決める
pub fn find(var: &str, name: &str) -> Option<String> {
    from(std::env::var(var).ok(), cfg!(windows), name)
}

fn from(env: Option<String>, windows: bool, name: &str) -> Option<String> {
    env.filter(|path| !path.is_empty())
        .or_else(|| windows.then(|| name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::from;

    #[test]
    fn the_wrapped_path_comes_first_and_windows_falls_back_to_the_name() {
        // Nix の包む側が渡すパスが先。無ければ、Windows は名前（claude-hooks の隣か PATH）
        assert_eq!(
            from(
                Some("/nix/store/x/bin/ja-terms".to_string()),
                true,
                "ja-terms"
            ),
            Some("/nix/store/x/bin/ja-terms".to_string())
        );
        assert_eq!(from(None, true, "ja-terms"), Some("ja-terms".to_string()));
        assert_eq!(from(None, false, "ja-terms"), None);
        // 空の値はパスでない（HOME と同じ）
        assert_eq!(
            from(Some(String::new()), true, "commit-refs"),
            Some("commit-refs".to_string())
        );
        assert_eq!(from(Some(String::new()), false, "commit-refs"), None);
    }
}
