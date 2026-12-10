# claude-harness

Claude Code のハーネス。PC 全体のセッションが読む指示、スキル、スクリプトと、決まりを機械的に守らせる hook、それらが使う CLI を
持つ。NixOS と home-manager の構成（[nixfiles](https://github.com/tagawa0525/nixfiles)）が flake input として取り込む。

## 中身

| 場所                                                                       | 何があるか                                                                                                                       |
| -------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `CLAUDE.md`、`.claude/skills/`                                             | このリポジトリだけの規則とスキル（配備の /harness-deploy、導入の /harness-install。このリポジトリのセッションが読み、配らない）  |
| `claude/`                                                                  | グローバルの指示（`CLAUDE.md`）、スキル、スクリプト、それらのテスト。`~/.claude` に配る元（ADR-0094）。構成は `claude/README.md` |
| `config/`                                                                  | `~/.config` に配る元（markdownlint のグローバルの設定（ADR-0093）、git のグローバルの attributes（ADR-0105））                   |
| `nix/claude-code.nix`                                                      | `~/.claude` への同期、`settings.json`、PreToolUse hook の登録                                                                    |
| `nix/git-hooks.nix`                                                        | git のグローバルの hook（pre-commit、pre-merge-commit、commit-msg、post-rewrite）                                                |
| `nix/git-attributes.nix`                                                   | git のグローバルの attributes（改行を LF にそろえる。ADR-0105）                                                                  |
| `crates/claude-hooks/`                                                     | PreToolUse hook（Rust 製の 1 バイナリ）                                                                                          |
| `crates/claude-setup/`                                                     | `~/.claude` への同期と `settings.json` の更新（Linux の activation と Windows の設置が呼ぶ）                                     |
| `crates/commit-refs/`、`crates/design-records/`、`crates/history-rewrite/` | hook とスキルが使う CLI                                                                                                          |
| `crates/ja-terms/`                                                         | 日本語の語の辞書と検査                                                                                                           |
| `nix/tests/`                                                               | Nix でビルドした hook を流す sh のテスト                                                                                         |
| `claude-settings.json`                                                     | `claude-setup settings` が `~/.claude/settings.json` に書く静的な設定（Linux の activation と Windows の設置が渡す）             |
| `docs/`                                                                    | OKF のバンドル（`docs/adr/` に決定の記録）。`design-records check` が `type` と `index.md` を検査                                |

## 取り込み方

```nix
inputs.claude-harness = {
  url = "github:tagawa0525/claude-harness";
  inputs.nixpkgs.follows = "nixpkgs";
  inputs.home-manager.follows = "home-manager";
};
```

home-manager の構成で `claude-harness.homeManagerModules.default` を import する。Claude Code の本体は入れないので、
取り込む側で入れる。

## Nix を使わずに入れる

ネイティブの Windows（WSL を使わない）と NixOS でない Linux では、Nix の代わりに `cargo install` と `claude-setup` で
`scripts/install.sh` から入れて使える（ADR-0084、ADR-0114）。前もって入れるものと手順は
[docs/install-with-cargo.md](docs/install-with-cargo.md) にある。

Windows の前提:

- symlink を作れること（開発者モードか `SeCreateSymbolicLinkPrivilege`）。無いと `worktree-add` の `.worktreelink` が使えない
- Git for Windows は新しい版にする。`commit-refs` の履歴の書き換えが使う `git fast-export --signed-commits` を、2.47.1 は知らない（2.56.1 では動いた。最小の版は確かめていない）

## 環境の層を重ねる

特定の環境（ホスト名、計算機の待ち行列、配備の手順）に固有の文と値は、このリポジトリに置かず、同じ形の `claude/`
（`CLAUDE.md`、`skills/`、`scripts/`）を持つ別のリポジトリ（環境の層）に置く（ADR-0111）。`claude-setup sync --site <層の clone>`
で 1 度渡すと記録され、その後の同期（`claude-sync`、home-manager の activation）は共通のハーネスの上に層を重ねる。
記録した層が origin を持つ clone なら、作業ツリーでなく origin の既定のブランチのコミットを配布する（書きかけを試すときは
`claude-setup sync --try-site <worktree>`。その回だけ配布し、記録は変えない）。層の
`CLAUDE.md` は共通の `CLAUDE.md` の後ろにつながり、層の `skills/` と `scripts/` は追加される。共通と同じ名前のスキルか
スクリプト（共通のスキルに層のファイルを加えることを含む）が層にあれば、同期は何も変えずに止まる。層を除外するときは `claude-setup sync --no-site`。

層のルートに `claude-settings.json` を置くと、`claude-setup settings` が記録した層の `permissions.allow` を共通の許可の
後ろに加え、`env` をキーごとに置く。ほかのキーは受けずに止まる（層が共通の設定を黙って置き換えないように）。

## GitHub Enterprise で使う

hook とスクリプトは、github.com と、環境変数 `CLAUDE_HOOKS_GITHUB_HOSTS`（カンマか空白で区切ったホストの一覧）の
ホストを GitHub とみなす（ADR-0113）。GitHub Enterprise の機械では、`gh auth login --hostname <ホスト>` でログインし、
`CLAUDE_HOOKS_GITHUB_HOSTS` にそのホストを設定する（シェルの環境か、settings.json の `env`）。設定しないと、リモートが
GitHub を指すかの判定（PR の流れを使うか）と、PR の URL の受け付けが、そのホストを GitHub とみなさない。

gh の `GH_HOST` は機械全体に設定しない。設定すると、gh はそのホストに合わないリモートのリポジトリ（同じ機械の
github.com のリポジトリ）を解けなくなる。

## 経緯

2026-11-12 に nixfiles から切り出した。履歴はハーネスのパスだけを残して引き継いでいる。切り出しの決定は nixfiles の
`docs/adr/0082-split-claude-harness-into-its-own-repository.md`。Slurm のクラスタの構成など、PC の構成の決定は nixfiles の
`docs/adr/` にある。
