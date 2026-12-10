---
type: ADR
status: proposed
date: 2026-12-10
requires: [ADR-0101, ADR-0111]
supersedes: []
superseded-by:
issues: ["#353"]
description: 環境に固有の値を、環境の層が持つ 1 つの設定ファイルから claude-hooks が読む
---

# ADR-0112: 環境に固有の値を、環境の層が持つ 1 つの設定ファイルから claude-hooks が読む

## 背景

ADR-0111 で、環境に固有の文と値を環境の層に置くと決めた。文（CLAUDE.md の節、スキル）は層のファイルとして重ねるが、
claude-hooks のコードが使う値は、今はコードの定数にある（#353 の一覧。2026-12-10 の main の `0d2bd492` で再確認）:

- `crates/claude-hooks/src/script/slurm_run.rs:28` の `NFS_ENTRY = "/mnt/r995/github"`、`:157` の `hostname() == "r995"`、
  `:572` の `~/github`（ジョブの走るホストの作業の根）と、その下の `slurm-logs`
- `crates/claude-hooks/src/script/slurm.rs:20` の `"timed"` と既定のパーティション `main`、
  `crates/claude-hooks/src/rules/guard_exclusive_slurm.rs:274` の `TIMED_PARTITION`
- `crates/claude-hooks/src/script/time.rs` の JST の固定（#353 の 2026-11-20 の追記）
- スケジューラがあることを前提にした hook（`guard_sbatch`、`guard_exclusive_slurm`、`guard_delegate_wait`）

環境変数で差し替えられるのは、テストのための `SLURM_RUN_NFS_ENTRY` など一部だけである。会社の環境のスケジューラは
Sun Grid Engine で（ユーザー 2026-12-10）、スケジューラは差し替えられる形にする（#353 の 2026-11-19 の決定）。

## 決定の要因

- 会社の値を、このリポジトリ（public）にもコードにも置かないこと（ADR-0111 の要因）
- 層が無い環境（スケジューラが無い機械を含む）で、スケジューラの hook が何もしないこと
- 値の誤り（書き損じたキー、読めないファイル）を黙って既定の値で動かさないこと（グローバルの指針の「エラーを握りつぶさない」）
- Windows と Linux で同じファイルを同じ場所から読むこと
- 値の意味を、設定ファイルの中にコメントで書けること（会社の側で層を書く人が、ハーネスのコードを読まずに書ける）

## 検討した案

- 案 A: 層の 1 つの TOML ファイル（`site.toml`）を、sync が `~/.claude/site.toml` に置き、claude-hooks が読む
- 案 B: 同じ形で JSON にする（claude-hooks が既に依存する serde_json で読める）
- 案 C: 値ごとの環境変数（`SLURM_RUN_NFS_ENTRY` の形を広げる）
- 案 D: 層ごとに claude-hooks をビルドし、値をビルドに埋める

## 決定と理由

案 A を採る。

- 層のルートに `site.toml` を置き、sync が `~/.claude/site.toml` に置く。claude-hooks は実行のたびにそこを読む。
  テストは環境変数でファイルの場所を差し替える
- 最初に持つ値は、今コードの定数にある環境の値だけにする: スケジューラの種類（`slurm`、後で `sge`。書かなければ無し）、
  ジョブの走るホストの名前、そのホストの作業の根、ほかのホストから見たその入口、ログの置き場所、既定のキューと
  排他のキュー（Slurm のパーティション）、時刻を書く時間帯。必要になるまでキーを増やさない
- ファイルが無ければ、スケジューラは無しで、スケジューラの hook は何もせず、`slurm-run.sh` などは設定が無いことを
  示して止まる。時間帯は UTC にする
- 知らないキー、型の違う値、読めないファイルは、既定の値で動かさずに止める。sync は置く前に形を確かめ、誤りがあれば置かない

案 B を採らないのは、JSON にはコメントが書けず、値の意味（どのホストから見たパスかなど）を層の作者に伝える場所が
ファイルの外になるため。TOML の crate（`toml`）は Rust の設定ファイルの事実上の標準で、依存の追加はグローバルの
指針の範囲にある。案 C を採らないのは、Windows と Linux とシェルごとに環境変数を設定する手順が要り、層のファイルとして
1 か所で配布できないため。案 D を採らないのは、会社の側で fork とビルドの手順を持つことになり、ADR-0111 の要因
（fork せずに使う）に反するため。

### 帰結

- 実装は未着手。claude-hooks に設定の読み取りと形の検査、`toml` の依存を追加し、上の定数を設定から読む形に替える。
  `claude-setup sync` が層の `site.toml` を確かめて置く
- 個人の層の `site.toml` に、今の定数の値（r995、`/mnt/r995/github`、`main` と `timed`、+09:00）を書く
- スケジューラの口（Slurm と Sun Grid Engine の差し替え）の形は、Sun Grid Engine の実装とともに別の ADR で決める。
  この ADR はスケジューラの種類を選ぶキーだけを決める

### 確認

- 設定が無いとき、スケジューラの hook が何もしないこと（テスト）
- 知らないキー、型の違う値、読めないファイルで止まること（テスト）
- 個人の層の値で、`slurm-run.sh` などの振る舞いが今と同じであること（今のテストを設定から値を渡す形にして通す）
- `crates/` を `r995`、`/mnt/r995`、`"timed"`、`JST` で検索し、残したものに理由があること
