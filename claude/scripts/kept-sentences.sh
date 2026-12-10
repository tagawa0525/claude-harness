#!/bin/sh
# kept-sentences.sh — 規則の文書を縮めたとき、今のバージョンの文のうち元のバージョンに無いものを出す。内容は
# claude-hooks script kept-sentences（Rust にして Windows でも Python なしで動かす）
#
# Usage: kept-sentences.sh --old <元のバージョン>... --new <今のバージョン>...
#        kept-sentences.sh --base <base> <パス>...
#   --old  縮める前のバージョン（複数なら、各ファイルを別々に文に切って、文の集合をまとめて比べる）
#   --new  縮めた後のバージョン（文を別のファイルに移したときは、移した先も並べる）
#   --base 各パスの <base> のバージョンを元のバージョンに、作業ツリーのバージョンを今のバージョンにする。文を移した先の新しいファイルと、移した元の
#          消したファイルも並べる（<base> に無いものは今のバージョンだけ、作業ツリーに無いものは元のバージョンだけに数える）
#
# 出力（元に無い文ごと）: CHANGED: <今のバージョンのファイル>:<文の始まる行>: <文>
# 終了コード: 0 どの文も元のバージョンにある / 1 元に無い文がある / 2 使い方の誤り、ファイルが読めない
. "$(dirname "$0")/lib/claude-hooks-script.sh"
claude_hooks_script kept-sentences "$@"
