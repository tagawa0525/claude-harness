---
name: harness-deploy
description: claude-harness の PR をマージした後の配備。post-merge-cleanup.sh が「NOTE: lock の更新と rebuild が要る」か「NOTE: claude-sync が要る」を出したときに使う。
---

# ハーネスの配備

マージした変更を、この機械の `~/.claude`、hook、git hook に入れる。ユーザーに依頼せず自分で実行する（sudoers の NOPASSWD で
通る）。複数の PR を続けてマージするときは、最後のマージの後に 1 度でよい。

## いつ実行するか

このリポジトリの `post-merge-cleanup.sh` が `NOTE: lock の更新と rebuild が要る` か `NOTE: claude-sync が要る` を出したとき。どの `NOTE:` でも下の
手順は同じで、lock を進めて rebuild し、claude-sync で main のバージョンを入れる。スキル、スクリプト、CLAUDE.md、共通の辞書の規則は
`claude-sync` だけで効くが、lock は進める（lock が古いと、次の rebuild の activation が lock のバージョンの内容に戻す）。

## 手順

1. 2 つのリポジトリが main にいて、ハーネスが origin/main と一致していることを確かめる（`nix-rebuild update` は nixfiles が
   main でないと止まる）。ハーネスの出力は `## main...origin/main` だけで、`[ahead` も `[behind` も無いこと。nixfiles は main にいればよい（遅れは `nix-rebuild update` が自分で取り込む）

   ```bash
   git -C ~/nix/claude-harness fetch -q && git -C ~/nix/claude-harness status -sb
   git -C ~/nix/nixfiles fetch -q && git -C ~/nix/nixfiles status -sb
   L=$(cat ~/.claude/.claude-sync-site 2>/dev/null) || L=~/nix/claude-harness-home   # 記録した層。無ければ記録する予定の clone
   git -C $L fetch -q && git -C $L remote set-head origin -a   # 同期は origin/HEAD の指すブランチを配布する
   for f in claude/skills/slurm-run/SKILL.md claude/scripts/slurm-run.sh claude/scripts/slurm-wait.sh claude/scripts/slurm-queue.sh claude/scripts/slurm-history.sh claude-settings.json; do git -C $L cat-file -e origin/HEAD:$f || echo "missing $f"; done
   git -C $L show origin/HEAD:claude/CLAUDE.md | grep -q '^### 計算' && echo layer-ok
   ```

   `layer-ok` が出ないか `missing` の行が出れば、層の PR のマージを待つ（同期は記録した層の origin/HEAD の指すブランチを
   配布する）。欠けたまま配備すると、共通から除いた /slurm-run と slurm-*.sh が ~/.claude から消え、共通の CLAUDE.md の
   「計算」の項が無い機械として、重い計算を手元で実行する。層の記録が無いときの記録は、手順 2 の後（下の 2 の最後の項）

2. 配備する。`run_in_background=true` の Bash で 1 本にし、終わりの通知を待つ（数分のビルドがある）

   ```bash
   nix-rebuild update claude-harness && claude-sync ~/nix/claude-harness
   ```

   - lock が既に進んでいれば「No changes to commit」で終わる（正常）
   - rebuild が止まり（下の「止まったとき」）、マージした変更が `claude-setup sync` の配布対象（`claude/`、`config/`、
     共通の辞書 `crates/ja-terms/prh.yml`）だけなら、`claude-sync ~/nix/claude-harness` だけを実行して先に効かせ、rebuild は
     原因を直してからやり直す。lock が古い間に rebuild すると、activation が lock のバージョンに戻すので、やり直すまでほかの
     rebuild を挟まない。ほかの `crates/` か `nix/` の変更を含むときは、スキルと hook のバージョンがずれるので、rebuild が通るまで
     claude-sync も実行しない。マージした変更が `claude/` だけでも、そのスキルが lock にまだ入っていない hook の変更と対に
     なっている（hook が照合する文字列を変えた前の PR の続き）ときは、先に入れると新しいスキルを前の hook が拒否するので、
     rebuild が通るまで claude-sync を実行しない
   - 層の記録が無かったなら、rebuild が通った後（`--site` を知る claude-setup が入り、lock が main に進んだ後）で、層の clone を書きかけの無い main に
     してから `claude-sync --site ~/nix/claude-harness-home` で記録する（`--site` の回は作業ツリーを配布し、記録した後の同期は
     origin/HEAD の指すブランチを配布する）。層の許可を settings.json に入れるため、今の home-manager の generation の
     activation を `~/.local/state/home-manager/gcroots/current-home/activate` で実行し直す（sudo は要らない。rebuild を
     もう 1 度実行しても、構成が同じなので activation は走らない）。activation は lock のバージョンの共通のハーネスを同期し直すので、
     rebuild が止まって claude-sync だけを先に実行した間は実行しない（先に入れた main のバージョンが lock のバージョンに戻る）。共通に同じ名前の
     スキルが残っている間（層に移す PR を配備する前）に記録すると、同期が重なりで止まる
3. 確かめる

   ```bash
   jq -r '.nodes["claude-harness"].locked.rev' ~/nix/nixfiles/flake.lock        # マージコミットの hash
   cmp ~/.config/ja-terms/prh.yml ~/nix/claude-harness/crates/ja-terms/prh.yml  # 共通の辞書が main と同じ
   ```

   変えた hook かスクリプトを、変更が見分けられる入力で 1 度動かす（新しく拒否する形、新しい出力の行）。バイナリへの
   grep は、文字列が圧縮や分割で見つからないことがあり、確認にならない
4. ほかのセッションが配備を待っていれば伝える

## 止まったとき

どの場合も、nix-rebuild は lock を元に戻して終わり、配備は前のバージョンのまま。

- hook（guard-exclusive-slurm）の拒否: 排他の `timed` の Slurm のジョブが走っている。拒否の文言の指示に従う
- `Harness contract check failed` で、出力に `✗` の行がある: nixfiles の `modules/home/parts/tests/harness-contract.sh` が、
  進めた lock のバージョンのハーネスを動かして、nixfiles との約束を確かめている（確かめる約束はそのスクリプトの冒頭）。`✗` の行が
  食い違い。ハーネスの側が約束を変えたなら nixfiles を合わせる PR を先に出し、検査の側の前提が古ければ検査を直す
  （マージの前に同じ検査を実行するのは `scripts/check-nixfiles-contract.sh`。直した後の確認にも使える）
- 同じ文言で `✗` の行が無い: 進めた lock で、この機械の構成を評価できない（nix の error の行が原因）
- ビルドの中のテストの失敗: 手元の `run-checks.sh` と CI が通っていれば、Nix のサンドボックスでだけ落ちる形（PATH に git が無い、
  ホームに辞書が無いなど）を疑う。同じ失敗は `nix flake check` で再現する

## ほかの機械

- NixOS の機械は、次の `nix-rebuild update`（毎日の自動更新を含む）で lock が進み、activation が `claude-setup sync` を呼ぶ。
  層を記録していない機械（共通から Slurm を除いた PR #471 の後に初めて更新する機械。r995 を含む）は、その更新で /slurm-run と
  slurm-*.sh を失うので、更新の後に、その機械で手順 2 の最後の項（層の記録と、activation の再実行）を行う。記録が済むまでの
  間は、共通の CLAUDE.md のとおり、重い計算はユーザーに確かめてから始める
- Windows の機械は /harness-install の更新の手順
