//! スクリプトが対象の PR を URL で受けるための解析。cwd のリポジトリに依らずその PR を読み書きするため、gh には
//! URL のホストとリポジトリを渡す（[`crate::gh::run_for_repo`]）。番号だけだと cwd のリポジトリの PR として読まれ、cd の付け忘れで別の
//! リポジトリの PR を読み書きする（ADR-0032）
//!
//! pre-merge-check も、gh が解いた PR の url からホストとリポジトリを取るのに使う

use regex::Regex;
use std::sync::LazyLock;

/// ホストは GitHub のホスト（github.com か一覧の GitHub Enterprise のホスト。[`crate::github::Hosts`]）だけを、
/// 解析の後に受ける（GitHub でないホストの URL を、GH_HOST に入れて gh に渡さない）。owner と repo は GitHub の名前に
/// 使える文字だけを受ける。案内のコマンド
/// （`-R` など）にそのまま書くので、`;` や空白を通さない。PR の下のページ（`/files`）と通知のクエリの付いた URL も、
/// 同じ PR を指すので受ける
static PR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^https://([A-Za-z0-9.-]+(?::[0-9]+)?)/([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)/pull/([0-9]+)(/[^?#]*)?(\?[^#]*)?(#(.*))?$",
    )
    .unwrap()
});

pub struct Pr {
    /// ホスト（`github.com` か GitHub Enterprise のホスト。小文字で、ポートを除く。gh はポートを除いたホスト名で
    /// ログインを記録するので、GH_HOST と `--hostname` にはこれを渡す）
    pub host: String,
    /// URL のホストとポート（URL を書き戻すときに使う）
    authority: String,
    /// `<owner>/<repo>`
    pub repo: String,
    pub number: String,
    /// `#` 以降（`#` を除く）。`#` が無ければ None
    pub fragment: Option<String>,
}

impl Pr {
    /// `#` 以降と下のページを除いた PR の URL
    pub fn url(&self) -> String {
        format!(
            "https://{}/{}/pull/{}",
            self.authority, self.repo, self.number
        )
    }

    /// URL のホストとポート（案内の URL を書くときに使う。gh に渡すホストは [`Pr::host`]）
    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// gh の `-R` に渡すリポジトリ（`[HOST/]OWNER/REPO`）。github.com ならホストを省く。省くと gh は GH_HOST の
    /// ホストを使うので、GitHub Enterprise の PR はホストを書く
    pub fn spec(&self) -> String {
        if self.host == crate::github::DEFAULT_HOST {
            self.repo.clone()
        } else {
            format!("{}/{}", self.host, self.repo)
        }
    }

    /// 案内に書く、PR のホストの API を呼ぶ gh のコマンド。gh api は `-R` を受けず GH_HOST のホストにつなぐので、
    /// GitHub Enterprise の PR は `--hostname` を書く
    pub fn api_command(&self) -> String {
        if self.host == crate::github::DEFAULT_HOST {
            "gh api".to_string()
        } else {
            format!("gh api --hostname {}", self.host)
        }
    }
}

/// `https://<ホスト>/<owner>/<repo>/pull/<番号>[/<ページ>][?<クエリ>]` を解析する。`#` の付いた URL は拒む
/// （コメントの URL を渡した呼び出しが、別に渡す comment_id と食い違っても気付けないため）。受けられなければ、
/// 標準エラーに出す理由を返す
pub fn parse(url: &str) -> Result<Pr, String> {
    parse_in(url, &crate::github::Hosts::from_env())
}

/// [`parse`] と同じだが、ホストを hosts で確かめる
fn parse_in(url: &str, hosts: &crate::github::Hosts) -> Result<Pr, String> {
    let pr = read(url, Some(hosts))?;
    if pr.fragment.is_some() {
        return Err(format!(
            "ERROR: PR の URL に # 以降を付けないでください（コメントは別の引数で渡す）: '{url}'"
        ));
    }
    Ok(pr)
}

/// [`parse`] と同じだが、`#` 以降の付いた URL（コメントの URL）も受け、`#` 以降を [`Pr::fragment`] に入れる
///
pub fn parse_allowing_fragment(url: &str) -> Result<Pr, String> {
    read(url, Some(&crate::github::Hosts::from_env()))
}

/// gh が返した PR の url（`gh pr view --json url`）を、ホストを確かめずに解析する。gh が解いてつないだホストなので、
/// 一覧に無い GitHub Enterprise のホストでも、そのホストに問い合わせる
pub fn parse_resolved(url: &str) -> Result<Pr, String> {
    read(url, None)
}

/// URL を解析する。hosts があれば、ホストがそこに無い URL を拒む
fn read(url: &str, hosts: Option<&crate::github::Hosts>) -> Result<Pr, String> {
    let not_a_pr_url = || {
        format!(
            "ERROR: 対象は PR の URL（https://<ホスト>/<owner>/<repo>/pull/<番号>。ホストは github.com か {} のホスト）で渡してください: '{url}'",
            crate::github::HOSTS_VAR
        )
    };
    let Some(caps) = PR_URL.captures(url) else {
        return Err(not_a_pr_url());
    };
    if hosts.is_some_and(|hosts| !hosts.is_host(&caps[1])) {
        return Err(not_a_pr_url());
    }
    // `.` と `..` は gh api の {owner}/{repo} に入り、API のパスを上に辿る（# の検査より先に見る）
    if [&caps[2], &caps[3]]
        .iter()
        .any(|name| *name == "." || *name == "..")
    {
        return Err(not_a_pr_url());
    }
    let authority = caps[1].to_ascii_lowercase();
    Ok(Pr {
        host: authority
            .split_once(':')
            .map_or(authority.as_str(), |(h, _)| h)
            .to_string(),
        authority,
        repo: format!("{}/{}", &caps[2], &caps[3]),
        number: caps[4].to_string(),
        fragment: caps.get(8).map(|m| m.as_str().to_string()),
    })
}

/// 解析の結果を受け、受けられなければ理由とスクリプトの使い方の文を標準エラーに出して None を返す
pub fn or_usage(parsed: Result<Pr, String>, usage: &str) -> Option<Pr> {
    match parsed {
        Ok(pr) => Some(pr),
        Err(why) => {
            eprintln!("{why}");
            eprintln!("{usage}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Hosts;

    const GHE: &str = "https://ghe.example.com/octo/repo/pull/7";

    #[test]
    fn a_pr_url_of_a_listed_host_is_read_with_its_host() {
        let pr = parse_in(GHE, &Hosts::with("ghe.example.com")).unwrap();
        assert_eq!(pr.host, "ghe.example.com");
        assert_eq!(pr.repo, "octo/repo");
        assert_eq!(pr.url(), GHE);
        assert_eq!(pr.spec(), "ghe.example.com/octo/repo");
    }

    #[test]
    fn a_pr_url_of_a_host_that_is_not_listed_is_refused() {
        assert!(parse_in(GHE, &Hosts::with("")).is_err());
    }

    #[test]
    fn a_url_that_gh_resolved_is_read_whatever_its_host() {
        // gh pr view が返した url のホストは、gh がつないだホスト
        let pr = parse_resolved(GHE).unwrap();
        assert_eq!(pr.host, "ghe.example.com");
        assert_eq!(pr.repo, "octo/repo");
    }

    #[test]
    fn a_fragment_is_refused() {
        assert!(parse_in(&format!("{GHE}#x"), &Hosts::with("ghe.example.com")).is_err());
    }

    #[test]
    fn a_port_stays_in_the_url_but_not_in_the_host() {
        let url = "https://ghe.corp:8443/octo/repo/pull/7";
        let pr = parse_in(url, &Hosts::with("ghe.corp")).unwrap();
        assert_eq!(pr.host, "ghe.corp");
        assert_eq!(pr.url(), url);
        assert_eq!(pr.spec(), "ghe.corp/octo/repo");
        assert_eq!(pr.api_command(), "gh api --hostname ghe.corp");
        assert_eq!(pr.authority(), "ghe.corp:8443");
    }
}
