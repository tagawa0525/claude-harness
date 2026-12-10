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
    fn github_com_is_a_github_host_without_listed_hosts() {
        let hosts = Hosts::with("");
        assert!(hosts.is_host("github.com"));
        assert!(hosts.is_host("GitHub.com"));
        assert!(!hosts.is_host("ghe.example.com"));
    }

    #[test]
    fn listed_hosts_are_github_hosts_besides_github_com() {
        let hosts = Hosts::with("ghe.example.com, GHE2.example.com");
        assert!(hosts.is_host("ghe.example.com"));
        assert!(hosts.is_host("GHE.example.com"));
        assert!(hosts.is_host("ghe2.example.com"));
        assert!(hosts.is_host("github.com"));
        assert!(!hosts.is_host("other.example.com"));
        assert!(!hosts.is_host(""));
    }

    #[test]
    fn remotes_mention_a_listed_host_by_their_host_or_its_ssh_alias() {
        let hosts = Hosts::with("ghe.example.com");
        assert!(hosts.mentions("origin\tgit@ghe.example.com:octo/repo.git (fetch)\n"));
        assert!(hosts.mentions("origin\thttps://GHE.example.com/octo/repo.git (push)\n"));
        assert!(hosts.mentions("origin\tgit@ghe.example.com-work:octo/repo.git (fetch)\n"));
        assert!(!Hosts::with("").mentions("origin\tgit@ghe.example.com:octo/repo.git (fetch)\n"));
    }

    #[test]
    fn a_listed_host_that_is_only_part_of_a_remote_host_or_path_is_not_mentioned() {
        let hosts = Hosts::with("git.corp");
        assert!(!hosts.mentions("origin\tssh://git.corp.example.org/team/repo.git (fetch)\n"));
        assert!(!hosts.mentions("origin\t/srv/git.corp/repo.git (fetch)\n"));
    }

    #[test]
    fn remotes_that_contain_github_com_mention_github() {
        // ssh の設定の別名（github.com-work）も github.com を含むので数える
        let hosts = Hosts::with("");
        assert!(hosts.mentions("origin\tgit@github.com-work:octo/repo.git (fetch)\n"));
        assert!(hosts.mentions("origin\thttps://github.com/octo/repo.git (fetch)\n"));
        assert!(!hosts.mentions("origin\t/srv/repo.git (fetch)\n"));
    }
}
