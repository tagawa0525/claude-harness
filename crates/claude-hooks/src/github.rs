//! GitHub のホストの判定。github.com と、gh の環境変数 GH_HOST のホスト（GitHub Enterprise）を GitHub とみなす。
//! gh がログインしたホストの一覧（hosts.yml）は読まない: トークンを持つ秘密のファイルで、設定の deny も読ませない
//! （`Read(~/.config/gh/**)`）。GitHub Enterprise の機械では、GH_HOST にそのホストを設定する

/// gh の既定のホスト
pub const DEFAULT_HOST: &str = "github.com";

fn gh_host() -> Option<String> {
    std::env::var("GH_HOST").ok()
}

/// GitHub のホスト（github.com と、空でない GH_HOST）
fn hosts(gh_host: Option<&str>) -> impl Iterator<Item = &str> {
    std::iter::once(DEFAULT_HOST).chain(gh_host.filter(|h| !h.is_empty()))
}

/// host が GitHub のホストか（大文字と小文字は区別しない）
pub fn is_host(host: &str) -> bool {
    is_host_with(host, gh_host().as_deref())
}

fn is_host_with(host: &str, gh_host: Option<&str>) -> bool {
    hosts(gh_host).any(|h| h.eq_ignore_ascii_case(host))
}

/// 文字列（`git remote -v` の出力や、リモートの URL）が GitHub のホストを含むか（大文字と小文字は区別しない）。
/// ホストの一致でなく含むかで見るのは、ssh の設定の別名（github.com-work）も gh が実のホストに解くため
pub fn mentions(text: &str) -> bool {
    mentions_with(text, gh_host().as_deref())
}

fn mentions_with(text: &str, gh_host: Option<&str>) -> bool {
    let text = text.to_ascii_lowercase();
    hosts(gh_host).any(|h| text.contains(&h.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_com_is_a_github_host_without_gh_host() {
        assert!(is_host_with("github.com", None));
        assert!(is_host_with("GitHub.com", None));
        assert!(!is_host_with("ghe.example.com", None));
    }

    #[test]
    fn the_host_of_gh_host_is_a_github_host_besides_github_com() {
        assert!(is_host_with("ghe.example.com", Some("ghe.example.com")));
        assert!(is_host_with("GHE.example.com", Some("ghe.example.com")));
        assert!(is_host_with("github.com", Some("ghe.example.com")));
        assert!(!is_host_with("other.example.com", Some("ghe.example.com")));
        // 空の GH_HOST は gh も使わない
        assert!(!is_host_with("", Some("")));
    }

    #[test]
    fn remotes_mention_github_when_they_contain_a_github_host() {
        let ghe = "origin\tgit@ghe.example.com:octo/repo.git (fetch)\n";
        assert!(mentions_with(ghe, Some("ghe.example.com")));
        assert!(!mentions_with(ghe, None));
        // ssh の設定の別名（github.com-work）も github.com を含むので数える
        assert!(mentions_with(
            "origin\tgit@github.com-work:octo/repo.git (fetch)\n",
            None
        ));
        assert!(!mentions_with("origin\t/srv/repo.git (fetch)\n", Some("")));
    }
}
