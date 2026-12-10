//! GitHub のホストの判定。github.com と、`CLAUDE_HOOKS_GITHUB_HOSTS`（カンマか空白で区切ったホストの一覧）の
//! GitHub Enterprise のホストを GitHub とみなす（ADR-0113）
//!
//! gh の GH_HOST は読まない: 機械全体に設定すると、gh はそのホストに合わないリモートのリポジトリを解けなくなる

/// gh の既定のホスト
pub const DEFAULT_HOST: &str = "github.com";

/// GitHub Enterprise のホストの一覧を受ける環境変数
pub const HOSTS_VAR: &str = "CLAUDE_HOOKS_GITHUB_HOSTS";

/// GitHub のホスト（github.com と一覧のホスト。小文字）
pub struct Hosts(Vec<String>);

impl Hosts {
    /// 環境変数 [`HOSTS_VAR`] の一覧から
    pub fn from_env() -> Hosts {
        Hosts::with(&std::env::var(HOSTS_VAR).unwrap_or_default())
    }

    /// github.com と、listed（カンマか空白で区切ったホスト）。URL の形（`https://ghe.corp/`）で書いたものもホストとして
    /// 読み、ポートは除く（リモートの URL のホスト（[`host_and_path`]）はポートを除くので、どちらとも比べられるように）
    pub fn with(listed: &str) -> Hosts {
        let mut hosts = vec![DEFAULT_HOST.to_string()];
        hosts.extend(
            listed
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(|h| {
                    let h = h
                        .strip_prefix("https://")
                        .or_else(|| h.strip_prefix("http://"))
                        .unwrap_or(h);
                    // API のパス（https://ghe.corp/api/v3）を書いても、最初の / までをホストとして読む
                    without_port(h.split('/').next().unwrap_or("")).to_ascii_lowercase()
                })
                .filter(|h| !h.is_empty()),
        );
        Hosts(hosts)
    }

    /// host が GitHub のホストか（大文字と小文字は区別せず、ポートは除いて比べる）
    pub fn is_host(&self, host: &str) -> bool {
        let host = without_port(host);
        self.0.iter().any(|h| h.eq_ignore_ascii_case(host))
    }

    /// 文字列（`git remote -v` の出力や、リモートの URL）が GitHub のリモートを含むか。github.com は含むかで見る
    /// （ssh の設定の別名 github.com-work も gh が実のホストに解く）。一覧のホストは、語ごとの URL のホストが一致するか、
    /// その別名（`<ホスト>-…`）のときだけ数える（短いホスト名を、別のホストやパスの一部で数えない）
    pub fn mentions(&self, text: &str) -> bool {
        text.to_ascii_lowercase().contains(DEFAULT_HOST)
            || text.split_whitespace().any(|word| {
                // ssh の設定の別名は、ssh が読む scp の形でだけ書け、ホスト名と違い . を含まない（git.corp-work）。
                // . を含む名前（git.corp-legacy.example.org）は実在のホストなので数えない
                let scp = !word.contains("://");
                host_and_path(word).is_some_and(|(host, _)| {
                    let host = host.to_ascii_lowercase();
                    self.0.iter().skip(1).any(|h| {
                        host == *h
                            || scp
                                && host
                                    .strip_prefix(h.as_str())
                                    .and_then(|r| r.strip_prefix('-'))
                                    .is_some_and(|alias| !alias.is_empty() && !alias.contains('.'))
                    })
                })
            })
    }
}

/// ホストからポートを除く
pub fn without_port(host: &str) -> &str {
    host.split_once(':').map_or(host, |(h, _)| h)
}

/// 文字列が GitHub のリモートを含むか（[`Hosts::from_env`] の [`Hosts::mentions`]）
pub fn mentions(text: &str) -> bool {
    Hosts::from_env().mentions(text)
}

/// URL のホストとパス（`<scheme>://[<user>@]<host>[:<port>]/<path>` の形と、git の scp の形 `[<user>@]<host>:<path>`）
pub fn host_and_path(url: &str) -> Option<(&str, &str)> {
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
    fn a_host_with_a_port_is_compared_without_the_port() {
        let hosts = Hosts::with("ghe.corp");
        assert!(hosts.is_host("ghe.corp:8443"));
        assert!(Hosts::with("ghe.corp:8443").is_host("ghe.corp"));
        assert!(hosts.mentions("origin\tssh://git@ghe.corp:8443/octo/repo.git (fetch)\n"));
    }

    #[test]
    fn listed_hosts_written_as_urls_are_read_as_hosts() {
        let hosts = Hosts::with("https://ghe.corp/, ghe2.corp/");
        assert!(hosts.is_host("ghe.corp"));
        assert!(hosts.is_host("ghe2.corp"));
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
    fn a_real_host_that_starts_with_a_listed_host_and_a_hyphen_is_not_an_alias() {
        let hosts = Hosts::with("git.corp");
        assert!(!hosts.mentions("origin\tgit@git.corp-legacy.example.org:team/repo.git (fetch)\n"));
        assert!(!hosts.mentions("origin\thttps://git.corp-work/team/repo.git (fetch)\n"));
        assert!(hosts.mentions("origin\tgit@git.corp-work:team/repo.git (fetch)\n"));
    }

    #[test]
    fn a_listed_host_written_with_a_path_is_read_as_its_host() {
        assert!(Hosts::with("https://ghe.corp/api/v3").is_host("ghe.corp"));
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
