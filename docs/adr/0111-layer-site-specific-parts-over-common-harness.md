---
type: ADR
status: accepted
date: 2026-12-10
requires: [ADR-0084, ADR-0091, ADR-0094]
supersedes: []
superseded-by:
issues: ["#353"]
description: 環境に固有の文と値を、共通のハーネスの上に claude-setup sync が重ねる環境の層に置く
---

# ADR-0111: 環境に固有の文と値を、共通のハーネスの上に claude-setup sync が重ねる環境の層に置く

## 背景

このハーネスを会社の環境でも使いたい（ユーザー 2026-11-19、2026-12-10）。ところが、この環境だけで成り立つ前提が、
コード、スクリプト、スキル、CLAUDE.md の文にまたがっている。#353 の一覧（2026-11-19 の main の `89642f34`）では、
コードとスクリプトで振る舞いを決めるものが 37 行、スキルと CLAUDE.md の文に書いたものが 40 行あった。いちばん大きいのは
r995 の Slurm を前提にしたもの（`claude/CLAUDE.md` のツールの節、`claude/skills/slurm-run/`、`claude/scripts/slurm-*.sh`、
`/delegate` と `/handoff` の待ちの規則）と、nixfiles を前提にした配備の手順（`.claude/skills/harness-deploy`）である。

会社の環境の事実（ユーザー 2026-12-10）:

- スケジューラは Sun Grid Engine（Slurm に替わる可能性も少しある。#353 の 2026-11-19 の決定）
- Git のホスティングは GitHub Enterprise（GHE）。Actions と Copilot のコードレビューが使える
- 導入は Nix もあるが、`claude-setup` が主になる見込み
- 会社の側ではハーネスを fork できない。public の GitHub は読める
- 会社の環境の固有の情報は、層として分けて社内の GHE に置く（ユーザー 2026-12-10）

このリポジトリは public（2026-12-10 に `gh repo view` で確認）なので、会社のホスト名、パス、キューの名前は置けない。

今の配布の仕組み（`crates/claude-setup/src/sync.rs`。2026-12-10 の main の `0d2bd492`）: `claude-setup sync [<ソース>]`
が、ソースのリポジトリの `claude/` から `~/.claude` に CLAUDE.md、commands、skills、scripts を置き、`HOME_FILES` の
ファイルをホームの下に置く。引数が無ければ `~/nix/claude-harness` の clone を `git pull --ff-only` で最新にしてから置く。
home-manager の activation は、flake のソース（store）を渡して同じ sync を呼ぶ（`nix/claude-code.nix`）。
settings.json は `claude-setup settings --static <JSON>` が、静的な設定をいちばん上のキーごとに置き換えて重ねる。

## 決定の要因

- 会社の環境が、ハーネスを fork せずに、public のハーネスをそのまま clone して使えること
- 会社の値と文を、このリポジトリ（public）に置かないこと
- 会社の層は GHE、個人の層は GitHub と、置き場所のホスティングが違っても同じ仕組みで重ねられること
- 個人の環境と会社の環境が、同じ仕組みで同じ形になること（共通のハーネスに特定の環境の記述を残さない）
- Nix の activation と、`claude-setup` だけの導入（Windows と素の Linux）の両方で同じ結果になること（ADR-0084）
- 共通のスキルを層が黙って上書きしないこと（同じ名前のスキルがあると、どちらが効いているか分からなくなる）

## 検討した案

層の置き場所:

- 案 A: 環境ごとに別のリポジトリ（手元のディレクトリ）に置き、`claude-setup sync` が共通のハーネスの上に重ねる
- 案 B: このリポジトリの `sites/<名前>/` に置き、設定で選ぶ
- 案 C: 環境ごとにハーネスを fork する
- 案 D: 個人の層を nixfiles に置く（会社の層は別のリポジトリ）

CLAUDE.md の重ね方:

- 案 M1: sync が、共通の CLAUDE.md の後ろに層の CLAUDE.md をつなげて `~/.claude/CLAUDE.md` に書く
- 案 M2: 共通の CLAUDE.md に、層のファイルを指す import（`@` の参照）を書き、層のファイルを `~/.claude` の下に置く
- 案 M3: 層の文を `~/.claude/rules/` の下に置く

記録した層の clone の読み方:

- 案 R1: origin の既定のブランチのコミットから配布する（作業ツリーを見ない）
- 案 R2: 作業ツリーから配布し、既定のブランチにいないか書きかけがあれば、activation を含むすべての同期を止める
- 案 R3: 作業ツリーから配布し、書きかけの層は activation では警告して除外し、共通の分だけを配布する

## 決定と理由

案 A と案 M1 を採る。

- 環境の層は、共通のハーネスと同じ形のディレクトリ（`claude/CLAUDE.md`、`claude/skills/`、`claude/scripts/`、
  値の設定ファイル。値の設定は ADR-0112）を持つ、ハーネスとは別のリポジトリにする。会社の層は社内の GHE に置く
  （ユーザー 2026-12-10）。sync は層を手元のディレクトリ（その clone）のパスで受け、ホスティングに触れない
- 個人の環境の層は、新しいリポジトリにする（ユーザー 2026-12-10）。r995 の Slurm の文、スキル、スクリプト、値と、
  nixfiles を前提にした手順をそこに移す。共通のハーネスには、特定のホストとパスを残さない
- `claude-setup sync` は、層を指定されると、共通のハーネスを置いた後に層を重ねる
  - CLAUDE.md: 共通の CLAUDE.md の後ろに、層の CLAUDE.md をつなげて書く（案 M1）
  - skills と scripts: 層のものを追加する。共通に同じ名前のスキルかスクリプトがあれば、置かずに止める
  - 配布したファイルの一覧（ADR-0091）に層の分も載せ、層から消したファイルも消す
- 層は、ユーザーが層の clone を `claude-setup sync --site <層>` で 1 度渡し、`~/.claude/.claude-sync-site` に記録する。
  層を渡さない次の sync（home-manager の activation と `claude-sync`）も、記録した層を重ねる。activation には `--site` を
  渡さない（nix store の層を記録すると clone の記録を上書きし、GC の後に同期が止まるので、store のパスは記録を拒む）。
  `--no-site` で記録を消す。記録した層が無くなれば、黙って層を除外せずに止める。層を変えた sync は、settings の再実行を
  知らせる
- 記録した層が origin の remote を持つ clone なら、作業ツリーでなく origin の既定のブランチのコミットの `claude/` と
  `claude-settings.json` を配布する（案 R1。ユーザー 2026-12-10）。既定のブランチは `origin/HEAD` で決め、無ければ推さずに
  止める。引数なしの sync は層を `git fetch` してから、activation は手元の origin の ref から配布する。`--site` で渡した回と、
  origin を持たない層は、作業ツリーのまま配布する。書きかけの層の worktree は `--try-site <dir>` でその回だけ配布し、記録は
  変えない（`--site` で試すと記録が worktree に置き換わり、worktree を消した後に activation が止まる）。
  activation の PATH に git があるとは限らないので、claude-setup は git を PATH に入れて包む（`package.nix`）。配布した層は `~/.claude/.claude-sync-site-snapshot` に
  コピーし、`claude-setup settings` もそのコピーの `claude-settings.json` を読む（sync と settings が同じバージョンを使う）
- 層のスキルとスクリプトの名前が、`~/.claude` に既にあって前の同期が配布していないもの（ユーザーが置いたスキル、Nix の
  activation が置く外部のスキル）と重なれば止める
- `claude-setup settings` は、記録した層のルートの `claude-settings.json`（共通のハーネスと同じ置き場所）を、共通の静的な
  設定の上に重ねる。`permissions.allow` は共通の許可の後ろに無いものだけを加え（例: `slurm-run.sh` の許可は層に移す）、
  `env` はキーごとに置く（GHE のホストの一覧 `CLAUDE_HOOKS_GITHUB_HOSTS` を層で配布する。ADR-0113）。共通と違う値の `env` と
  ほかのキーは、層が共通の設定を黙って置き換えないよう、受けずに止める
- 共通と層の重なりは、skills と scripts の下のいちばん上の名前（スキルのディレクトリ、スクリプトのファイルかディレクトリ）で
  数え、大文字と小文字は ASCII の範囲で畳む（層が共通のスキルのディレクトリにファイルを加えることも、Windows と macOS の
  ファイルシステムで同じ名前になることも止める）

案 B を採らないのは、このリポジトリが public で会社の層を置けず、個人の層だけが `sites/` に、会社の層が外にある、
2 つの形ができるため。案 C を採らないのは、会社の側で fork ができず、fork できても共通の変更を取り込む手間が環境ごとに
かかるため。案 D を採らないのは、`claude-setup` だけで入れる機械（Windows）でも、層のために nixfiles を clone することに
なるため。

案 R2 を採らないのは、層の clone でブランチを切って作業している間、毎日の rebuild を含む activation が止まるため
（実装の途中で試し、ローカルレビューで見つかった）。案 R3 を採らないのは、層の規則とスキルが黙って一時的に消えるため。
案 R1 は、層の clone の状態によらず、レビューしてマージした内容だけを配布する。

案 M2 を採らないのは、層が無い環境で import の先が無いときの Claude Code の挙動を確かめておらず、共通の CLAUDE.md に
層の存在を前提にした行を置くことになるため。案 M3 も、Claude Code の `rules` のディレクトリの読み方（ユーザーの
ディレクトリで効くか、読む順）を確かめていない機能に頼ることになる。案 M1 は sync の中で完結し、Claude Code の機能に
依存しない。

### 帰結

- `claude-setup sync` の層（`--site`、`--no-site`、記録、重ねる処理、同じパスの検査、層の pull）は
  `crates/claude-setup/src/sync.rs`、settings に層の設定を重ねる処理は `crates/claude-setup/src/settings.rs` の
  `layer_site` にある
- 個人の層は tagawa0525/claude-harness-home（public。ユーザー 2026-12-10）。`/slurm-run`、`slurm-*.sh`、その許可を
  そこへ移し、共通の CLAUDE.md、/delegate、/handoff、/history-rewrite は、計算の手順を「環境の層の CLAUDE.md の「計算」の
  項」と指すスケジューラによらない書き方にした（ユーザー 2026-12-10）。層の CLAUDE.md の「計算」の項が、計算のスキルと、
  投げる、待つ、待ち行列を見るコマンドと、出力の行を示す。`.claude/skills/harness-deploy` は、このリポジトリの開発の手順で
  配布しないので残し、配備の前に層の記録を確かめる手順を加えた。順序は、層の PR（Slurm の内容を層の main に置く）の
  マージ、共通から除く PR のマージと配備、各機械での層の記録の順（記録より先に層の main に内容が要り、共通に同じ名前が
  残る間に記録すると同期が重なりで止まる。共通から除いてから記録するまでの間、その機械には /slurm-run が無い）
- nixfiles は、個人の層を flake の input にせず、各機械で層の clone を 1 度 `--site` で記録する（activation は記録した
  clone を重ねる）
- 重なりの検査は、Nix の activation が `~/.claude/skills/` に置く外部のスキル（flake の input。`nix/claude-code.nix`）を
  知らない。外部のスキルと同じ名前のスキルを層に置くと、rebuild と sync が交互に上書きする。外部のスキルの名前は Nix の
  側にしか無いので、層のスキルの名前を外部のスキルと重ねない（層を作るときに確かめる）
- `~/.claude` の配布物の書き込みを止める hook（block-claude-generated-write）は、層から配布したファイルを直す先に層を示す
- スケジューラの hook（`guard_sbatch`、`guard_exclusive_slurm`、`guard_delegate_wait`）は claude-hooks の中に残り、
  値の設定で有効にする（ADR-0112）

### 確認

- 層の重ね方、重なりの検査、記録、層の clone のコミットからの配布、settings の重ね方は、`crates/claude-setup/tests/sync.rs` と
  `crates/claude-setup/tests/settings.rs` のテストで確かめる。層を指定しない sync の結果は、前からのテストがそのまま通る
- 共通のハーネスの `claude/` を `r995`、`/mnt/r995`、`nixfiles` で検索し、残したものに理由があること。2026-12-10 の
  個人の層に移した PR の時点で、残るのは `claude/README.md` の nixfiles の 2 か所（Nix で取り込む経路の説明。README は
  `~/.claude` に配布しない）、`claude/tests/skills.sh` のコメントの nixfiles の 2 か所（ADR の番号の検査の経緯）、
  `claude/tests/scripts/check-nixfiles-contract.sh`（nixfiles との約束の検査のテスト）と、テストのコメントと例の文字列。claude-hooks の
  Slurm の実装と hook（guard-sbatch のテストのパスの例外を含む）と、`slurm-run.sh` を名指しする文（guard-sbatch、
  guard-exclusive-slurm、wait-step の NEXT:）は、値の設定ファイル（ADR-0112）で切り替えるときに扱う。層のラッパーが依存する
  共通の `lib/claude-hooks-script.sh` とサブコマンドの名前は、共通の `claude/tests/scripts/slurm-*.sh` が、層と同じ形の
  ラッパーを作って確かめる
