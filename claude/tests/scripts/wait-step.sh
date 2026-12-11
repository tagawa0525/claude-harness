#!/usr/bin/env bash
# claude/scripts/wait-step.sh（/delegate のサブエージェントが、ターンを終えずに待つ 1 ステップ）の配備の確認
#
# 実行: bash claude/tests/scripts/wait-step.sh（まとめて実行: bash claude/tests/scripts.sh）

# 実装は claude-hooks script wait-step。判定の場合分けは crates/claude-hooks/tests/script_wait_step.rs が確かめ、ここでは
# sh からブランチでビルドしたバイナリを呼べることと、出力の行の形を確かめる
source "$(dirname "$0")/../claude-hooks-bin.sh"
source "$(dirname "$0")/../lib.sh"

WAIT="$SCRIPTS_DIR/wait-step.sh"
export TMPDIR="$TEST_ROOT/tmp"
mkdir -p "$TMPDIR"
export WAIT_STEP_SECONDS=1 WAIT_STEP_LIMIT=60
log="$TEST_ROOT/job.out"
: >"$log"
# NEXT の行は ~ を展開しない形でコマンドを出す
# shellcheck disable=SC2088
shown='~/.claude/scripts/wait-step.sh'

it "wait-step: 待つものが終わらなければ、1 ステップの時間で WAIT と次の行動を出して 0 で返る（失敗に見せない）"
out=$("$WAIT" /wt/a "$log")
assert_eq 0 $?
assert_contains "$out" "WAIT:"
assert_contains "$out" "NEXT: ターンを終えずに、同じ引数でもう一度呼ぶ"
# DONE と同じ 0 で返るので、行で見分けられることを確かめる
assert_not_contains "$out" "DONE:"
assert_not_contains "$out" "END:"

it "wait-step: 待っている background の出力が終わると、DONE と残りの呼び直しと --end のコマンドを出して 0 で返る"
printf 'job output\n[exited with code 0]\n' >"$TEST_ROOT/done.out"
out=$("$WAIT" /wt/b "$log" "$TEST_ROOT/done.out")
assert_eq 0 $?
assert_contains "$out" "DONE: $TEST_ROOT/done.out"
assert_contains "$out" "$shown /wt/b $log で呼び直し"
assert_contains "$out" "$shown --end /wt/b"

it "wait-step: 待ち始めから線を超えると、END と、待ちをやめて報告して終える次の行動を出して 3 で返る"
# 時刻を渡して壁の時計の進みに頼らない。100 秒に待ち始めて 101 秒に WAIT で返り、続けて呼ぶと 102 秒に END
WAIT_STEP_NOW=100 WAIT_STEP_LIMIT=2 "$WAIT" /wt/c "$log" >/dev/null
out=$(WAIT_STEP_NOW=101 WAIT_STEP_SECONDS=2 WAIT_STEP_LIMIT=2 "$WAIT" /wt/c "$log")
assert_eq 3 $?
assert_contains "$out" "END:"
assert_contains "$out" "NEXT: 待つのをやめる"

it "wait-step: --end で待ちを消して 0 で返る"
"$WAIT" --end /wt/c
assert_eq 0 $?

it "wait-step: 鍵が無ければ使い方を出して 1 で返る"
out=$("$WAIT" 2>&1)
assert_eq 1 $?
assert_contains "$out" "Usage"

finish
