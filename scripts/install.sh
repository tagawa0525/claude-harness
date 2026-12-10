#!/usr/bin/env bash
# ネイティブの Windows の Git Bash と NixOS でない Linux で、このスクリプトのある clone から ~/.claude にハーネスを入れる
# （docs/install-with-cargo.md）。前もって入れるものは docs/install-with-cargo.md の手順で済ませておく。何度流してもよく、
# 更新は clone を pull してからもう一度流す（crate のバージョンは変えないので --force で入れ直す）。
set -euo pipefail

# home-manager の管理する機械では、入れたバイナリが activation の link と衝突し、settings.json の登録は次の activation が
# 上書きする。何も変えずに止める
if [ -e /etc/NIXOS ] || case $(readlink ~/.claude/bin/claude-hooks 2>/dev/null) in /nix/store/*) true ;; *) false ;; esac; then
  echo "この機械の ~/.claude は home-manager が管理しています。claude-harness の homeManagerModules.default を import して rebuild してください（README の「取り込み方」）" >&2
  exit 1
fi

# Git Bash では exe の名前に .exe が付き、hook の登録には Windows の形のパスを渡す
case $(uname -s) in
MINGW* | MSYS*) ext=.exe windows=1 ;;
*) ext="" windows="" ;;
esac

# clone の場所はスクリプトの位置から決める（機械によって ~/nix/claude-harness でも ~/github/claude-harness でもよい）
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo"

crates=(claude-hooks ja-terms commit-refs claude-setup history-rewrite design-records)

# Windows は動いている exe の上へ置き換えるのを拒む（os error 5）が、リネームと、Git Bash の rm での削除は許す（動いている
# プロセスはそのまま動く。Linux も同じで、OS によらず同じ手順にする）。ほかのセッションの hook が動かしている間も入れ直せるよう、入っている exe を退けてから入れ、
# 入れた後に消す。settings.json が指す exe が無くなると、すべてのセッションの hook が動かなくなるので、入れるのに
# 失敗したときも、途中で止められたとき（Git Bash は SIGINT、SIGTERM、SIGHUP でも EXIT の trap を実行する）も、退けた exe を戻す
pending=""
build=""
put_back() {
  mv "$1" "${1%.old-*}" || {
    echo "退けた exe を戻せませんでした。$1 を ${1%.old-*} に戻してください" >&2
    return 1
  }
}
restore() {
  if [ -n "$pending" ] && ! [ -e "${pending%.old-*}" ]; then
    put_back "$pending" || true
  fi
}
# 一時のディレクトリを消せなくても入れ直しは済んでいるので、終了コードを変えずに通知する
trap 'restore; [ -z "$build" ] || rm -rf "$build" || echo "一時のディレクトリを消せませんでした: $build" >&2' EXIT
# 消せなくても入れ直しは済んでいるので、止めずに通知する（次の回にまた消す）
remove_old() {
  rm -f "$1" || echo "退けた exe を消せませんでした（次の回にまた消します）: $1" >&2
}

# 前の回が戻す前に止まって残した退けた exe は、対の exe が無ければそれが唯一の exe なので戻し、あれば消す。
# 同じ exe の残りが複数あれば、新しいもの（名前の時刻が大きく、glob の順で後のもの）を戻す
olds=(~/.claude/bin/*"$ext".old-*)
for ((i = ${#olds[@]} - 1; i >= 0; i--)); do
  old=${olds[i]}
  if ! [ -e "$old" ]; then
    continue
  elif [ -e "${old%.old-*}" ]; then
    remove_old "$old"
  else
    put_back "$old"
  fi
done

# 入っている exe に触れる前に、一時のディレクトリへ入れてビルドを済ませる（失敗しても、入っている
# バージョンはそのまま動く）。--path の install は crate の target（crates/<crate>/target）でビルドするので、
# 下の ~/.claude への install はビルド済みのものを置くだけで終わり（手元の測定で 0.07 秒）、exe の無い間は短い。
# target は回をまたいで残る
build=$(mktemp -d)
for crate in "${crates[@]}"; do
  cargo install --locked --force --root "$build" --path "crates/$crate"
done

# claude-hooks を Linux と同じ ~/.claude/bin に置くのは、スキルの sh のスクリプトがこのパスで呼ぶため
for crate in "${crates[@]}"; do
  exe=~/.claude/bin/$crate$ext
  if [ -e "$exe" ]; then
    pending="$exe.old-$(date +%s)-$$"
    mv "$exe" "$pending"
  fi
  cargo install --locked --force --root ~/.claude --path "crates/$crate"
  if [ -n "$pending" ]; then
    old=$pending
    pending=""
    remove_old "$old"
  fi
done

hook=~/.claude/bin/claude-hooks$ext
if [ -n "$windows" ]; then
  hook=$(cygpath -w "$hook")
else
  # git hook の gitleaks は、claude-hooks の隣で探す（hook を起動する git の PATH に頼らない。Windows は PATH の前に
  # claude-hooks のディレクトリを探すので、名前で起動して見つかる）。開き直したシェルでは ~/.claude/bin が PATH の先頭に
  # あり、前の回の link が先に見つかって自分を指す link になるので、~/.claude/bin を除いた PATH で探す
  path_rest=$(tr ':' '\n' <<<"$PATH" | grep -vxF -e "$HOME/.claude/bin" -e "$HOME/.claude/bin/" | paste -sd: -)
  if gitleaks=$(PATH=$path_rest command -v gitleaks); then
    ln -sfn "$gitleaks" ~/.claude/bin/gitleaks
  else
    echo "gitleaks が PATH にありません。入れてからもう一度流してください。無いと git hook がすべてのコミットを止めます（docs/install-with-cargo.md）" >&2
    missing_gitleaks=1
  fi
fi
~/.claude/bin/claude-setup sync "$repo"
~/.claude/bin/claude-setup settings --static claude-settings.json --pre-tool-use "$hook" --stop "$hook" --user-prompt-submit "$hook"

# スキルと hook の修正方法の文は claude-setup と commit-refs を名前で呼ぶ。Claude Code の Bash ツールも ~/.bashrc を読む。
# Linux は ~/.profile にも書く（Debian 系の ~/.bashrc は対話でないシェルでは冒頭で return し、末尾の行に届かない。
# ログインシェルは ~/.profile を読む）
path_line='export PATH="$HOME/.claude/bin:$PATH"'
rcs=(~/.bashrc)
if [ -z "$windows" ]; then
  rcs+=(~/.profile)
fi
for rc_file in "${rcs[@]}"; do
  if ! grep -qsxF "$path_line" "$rc_file"; then
    echo "$path_line" >>"$rc_file"
    echo "$rc_file で ~/.claude/bin を PATH の先頭に追加しました。シェル（Windows は Git Bash）を開き直してください"
  fi
done

# Stop の hook が自動メモリを refs/memory-backup に退避する先。.gitignore は同期したものと自動メモリだけを除外の対象から
# 取り除く（すべてを除外すると、Claude Code の Grep が ~/.claude の中のスキルも自動メモリも見つけなくなる）。
# 上の階層のリポジトリの下にあるときは、そのリポジトリとの兼ね合いで決めることなので、作らずに通知する
top=$(git -C ~/.claude rev-parse --show-toplevel 2>/dev/null) || top=""
if [ -z "$top" ]; then
  git init -q -b main ~/.claude
elif ! [ "$top" -ef ~/.claude ]; then
  # shellcheck disable=SC2088 # 通知の文の ~ は、ユーザーに見せるパスの表記で、展開しない
  echo "~/.claude は $top のリポジトリの下にあるので、自動メモリの退避のリポジトリを作りません（docs/install-with-cargo.md）" >&2
fi
if [ -z "$top" ] || [ "$top" -ef ~/.claude ]; then
  [ -e ~/.claude/.gitignore ] || printf '%s\n' '/*' '!/.gitignore' '!/CLAUDE.md' '!/skills/' '!/scripts/' \
    '!/projects/' '/projects/*/*' '!/projects/*/memory/' >~/.claude/.gitignore
fi

# ユーザーの attributes と core.hooksPath を奪わずに止まりうる 2 つは、止まってもほかの手順が済んでいるよう最後に置き、
# 片方が止まっても、もう片方は流す
rc=${missing_gitleaks:-0}
~/.claude/bin/claude-setup git-attributes --from config/git/attributes || rc=1
~/.claude/bin/claude-setup git-hooks --bin "$hook" || rc=1
exit "$rc"
