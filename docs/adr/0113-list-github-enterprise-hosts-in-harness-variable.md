---
type: ADR
status: accepted
date: 2026-12-10
requires: [ADR-0032]
supersedes: []
superseded-by:
issues: ["#466", "#353"]
description: GitHub Enterprise のホストを、gh の GH_HOST でなくハーネスの変数 CLAUDE_HOOKS_GITHUB_HOSTS で受ける
---

# ADR-0113: GitHub Enterprise のホストを、gh の GH_HOST でなくハーネスの変数 CLAUDE_HOOKS_GITHUB_HOSTS で受ける

## 背景

会社の環境の Git のホスティングは GitHub Enterprise（GHE）で、Copilot のコードレビューも使う（ユーザー 2026-12-10。#353）。
claude-hooks は GitHub のホストを github.com に決め打ちしていた（#466。2026-12-10 の main の `0d2bd492`）:

- PR のスクリプトは PR の URL を `https://github.com/...` の形だけで受け、gh に `GH_HOST=github.com` を渡す（ADR-0032）
- リモートが GitHub を指すかの判定（`git::has_github_remote`、git-info、git-merge-state、worktree-add、post-merge-cleanup）は、
  `git remote -v` に `github.com` を含むかで見る
- pre-merge-check は、`-R` と PR の url の github.com のほかのホストを「検査の対象にしない」として、マージの前の検査を
  素通りさせる

URL で受けるスクリプトは URL からホストを取れるが、リモートの判定は、どのホストが GHE かを知らないと決められない。

gh の振る舞い（gh の文書と、ローカルレビューの指摘。2026-12-10）:

- `GH_HOST` は、リポジトリの文脈でホストを決められないときの既定のホスト。`GH_HOST` があると、gh はそのホストの
  リモートだけを数え、合うものが無ければ「none of the git remotes configured for this repository correspond to the
  GH_HOST environment variable」で失敗する
- `gh api` は cwd のリポジトリのホストでなく、`GH_HOST`（無ければ gh の既定のホスト。ログインしたホストが 1 つなら
  そのホスト）につなぐ（ADR-0032 の 2026-10-12 の確認と同じ）
- gh がログインしたホストの一覧は `hosts.yml`（`~/.config/gh/` か `%AppData%/GitHub CLI/`）にあり、トークンを含む

## 決定の要因

- 同じ機械で github.com と GHE の両方のリポジトリを扱えること（会社の機械で、このハーネスの github.com のリポジトリも使う）
- 秘密のファイルを読まないこと（設定の `permissions.deny` が `Read(~/.config/gh/**)` を持つ。ADR-0109）
- GHE の PR を、github.com と同じ検査に通すこと（素通りさせない）
- 判定を hook の中で速く済ませること（gh をネットワークで呼んで判定しない）

## 検討した案

- 案 A: ハーネスの環境変数 `CLAUDE_HOOKS_GITHUB_HOSTS`（カンマか空白で区切ったホストの一覧）で GHE のホストを受ける
- 案 B: gh の `GH_HOST` のホストを GitHub のホストとみなし、GHE の機械では `GH_HOST` を設定する
- 案 C: gh の `hosts.yml` を読み、ログインしたホストを GitHub のホストとみなす
- 案 D: `gh auth status` を呼んで、ログインしたホストを得る
- 案 E: 環境の層の値の設定ファイル（ADR-0112）に書く

## 決定と理由

採用: 「案 A」。

- GitHub のホストは、github.com と `CLAUDE_HOOKS_GITHUB_HOSTS` の一覧のホスト（`crates/claude-hooks/src/github.rs` の `Hosts`）
- PR の URL は、ホストが GitHub のホストのものだけを受け、gh を PR のホストに向ける（`GH_HOST=<PR のホスト>`。ADR-0032 の
  「`GH_HOST=github.com` も export する」を変える）
- 一覧のホストは、URL の形（`https://ghe.corp/api/v3`）で書いたものも最初の `/` までをホストとして読み、ホストはポートを
  除いて比べる（リモートの URL のホストはポートを除いて読むので、既定でないポートの GHE も 1 つの書き方で設定できる）。
  PR の URL のポートは、gh に渡すホスト（GH_HOST、`--hostname`、`-R`）から除き、案内の URL にだけ残す（gh はポートを
  除いたホスト名でログインを記録する）
- pre-merge-check は、gh が返した PR の url（`gh pr view --json url`）のホストを、gh が解いてつないだホストとして一覧を
  問わず使う。url を読めなければ `-R` のホスト、ホストの無い `-R`（`OWNER/REPO`）なら gh と同じく GH_HOST か
  github.com、`-R` も無ければ cwd のリポジトリの url（`gh repo view`）のホスト。どれも読めなければ `GH_HOST` を触らず
  gh の既定のホストに任せる。PR のホストが一覧に無ければ、一覧に追加するよう示して止め、`/gh-actions-check` の案内を書かない
  （止めた後に案内する PR のスクリプトが、一覧に無いホストの URL を受けないため）。案内の URL は PR の url のポートを残す
- リモートの判定は、github.com は含むかで見て（ssh の設定の別名 `github.com-work` を数える）、一覧のホストは語ごとの URL の
  ホストが一致するか、scp の形の ssh の別名（`<ホスト>-<. を含まない名前>`）のときだけ数える（短いホスト名を、別の
  ホストやパスの一部で数えない。`git.corp-legacy.example.org` は実在のホスト）
- 会社の機械では、`CLAUDE_HOOKS_GITHUB_HOSTS` を、シェルの環境か、Claude Code の settings.json の `env` で設定する

案 B を採らないのは、機械全体に `GH_HOST` を設定すると、gh がその機械の github.com のリポジトリを解けなくなるため
（背景の gh の振る舞い。最初の実装はこの案で、ローカルレビューで見つかった）。案 C を採らないのは、トークンを含む
秘密のファイルを hook が読むことになり、設定の deny と食い違うため。案 D を採らないのは、hook のたびに gh を起動する
時間がかかり、gh がトークンを確かめにネットワークにつなぐことがあるため。案 E は、値の設定ファイルがまだ無く（ADR-0112 は
proposed）、PR の流れを GHE で動かすことを先に済ませるために採らない。値の設定ファイルを実装するときに、この一覧を
そこに移すかを決める。

### 帰結

- GHE の機械では、`gh auth login --hostname <ホスト>` と `CLAUDE_HOOKS_GITHUB_HOSTS` の設定が要る（README の
  「GitHub Enterprise で使う」）。設定しないと、GHE のリモートを GitHub のリモートとみなさず、GHE の PR の URL を拒む
- pre-merge-check の API の呼び出しは、PR のホストを `GH_HOST` で渡す（`gh::gh_on`）
- http で配る GHE は受けない（PR の URL は `https://` だけを読む。会社の GHE が http なら、そのときに対応する）
- pre-merge-check は、PR の url も `-R` も無いとき、cwd のリポジトリに `gh repo view` を url、owner、name の 3 回呼ぶ。
  1 回にまとめると sh のテストの偽の gh の応答を作り直すことになるので、まとめていない

### 確認

- `crates/claude-hooks/src/github.rs` の単体のテストで、一覧のホストの判定と、部分の一致で数えないこと
- `tests/script_get_pr_info.rs` などで、一覧のホストの PR の URL では gh に `GH_HOST=<PR のホスト>` を渡し、一覧に無い
  ホストの URL は、gh の `GH_HOST` があっても拒むこと
- `src/script/pr_url.rs` の単体のテストで、gh が返した url は一覧を問わずに読むこと
