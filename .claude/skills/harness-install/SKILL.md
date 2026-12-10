---
name: harness-install
description: claude-harness を新しい機械に入れるとき、入れた機械を更新するとき、入れた後に動いているかを確かめるときに使う。
---

# ハーネスの導入と更新

手順の本文は README と `docs/install-with-cargo.md` にあり、ここには入口と、入れた後の確認だけを書く（手順をここにコピーしない。
コピーは片方だけが直って古くなる）。

## NixOS と home-manager

- 入れる: README の「取り込み方」のとおり、取り込む側の flake に input を追加し、home-manager の構成で module を import して
  rebuild する。Claude Code の本体は取り込む側で入れる
- 更新する: 取り込む側で lock を進めて rebuild する（この機械では /harness-deploy）。activation が `claude-setup sync` を呼び、
  `~/.claude` と `~/.config` に配布するファイルを置く
- `claude-setup sync` が配布するもの（`crates/claude-setup/src/sync.rs` の冒頭に一覧）だけを急いで入れるときは `claude-sync`（引数なしは既定の clone
  `~/nix/claude-harness` を pull してから同期する）

## Windows と NixOS でない Linux

- 入れる、更新する: `docs/install-with-cargo.md` を上から実行する（clone から入れる部分は `scripts/install.sh`）。更新は、clone を pull してスクリプトを再実行する

## 環境の層

この機械に固有の文、スキル、スクリプト（個人の環境では r995 の Slurm）は、環境の層（tagawa0525/claude-harness-home）にある。
共通のハーネスから層の内容を除いた後のバージョン（共通に同じ名前のスキルが残っていると、同期が重なりで止まる）を入れた後に
1 度、層の clone を書きかけの無い main にし、`git remote set-head origin -a` で origin/HEAD を決めてから
（同期は origin/HEAD の指すブランチを配布する）、`claude-setup sync --site <層の clone>`（NixOS では
`claude-sync --site ~/nix/claude-harness-home`）で記録し、層の許可を settings.json に入れる（NixOS では /harness-deploy の手順 2 の層の記録の項のとおり、rebuild が通った後に今の generation の activation を実行し直す、Windows と NixOS でない Linux では `scripts/install.sh` の再実行。どちらも
`claude-setup settings --static ...` を実行する。README の「環境の層を重ねる」）。

## 入れた後の確認

```bash
ls ~/.claude/bin                                    # claude-hooks と ja-terms（Windows と NixOS でない Linux は claude-setup などの 6 つ）
ls ~/.claude/CLAUDE.md ~/.claude/skills ~/.claude/scripts
cat ~/.claude/.claude-sync-site                     # 記録した環境の層
ls ~/.config/ja-terms/prh.yml ~/.config/markdownlint/config
git config --global core.hooksPath                  # ~/.config/git/hooks
```

- hook が効いていること: Claude Code のセッションで、止められるはずのコマンドを 1 つ試す（`git add -A` は guard-git-add が
  拒否する）
- 辞書が効いていること: 一時のファイルに、辞書（`crates/ja-terms/prh.yml`）の specs のうち `from` と `to` が違う例の `from` を 1 つ書き、`~/.claude/bin/ja-terms check <ファイル>` が止めることを見る
- どれかが無いか効かなければ、入れる手順のうち、そのファイルを置くステップ（上の入口の文書）に戻る
