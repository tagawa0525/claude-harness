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
