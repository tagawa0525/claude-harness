#!/usr/bin/env bash
# claude/scripts の git 操作（worktree-add / rename-branch / rename-plan / git-info / post-merge-cleanup） のテスト
#
# 実行: bash claude/tests/scripts/git-workflow.sh（まとめて実行: bash claude/tests/scripts.sh）
#
# 実物の gh・ruff 等は使わず、make_fake_tool で PATH 先頭に置いた偽コマンドで
# 「スクリプトが何を呼び、出力をどう判定するか」を検証する。

# post-merge-cleanup が予約のタグを消すのに使う design-records（設計の記録の CLI）は、リポジトリのクレートを
# ビルドして PATH の先頭に置く。lib.sh が HOME を差し替える前にビルドする（~/.cargo/config.toml の sccache 等を使うため）
DESIGN_RECORDS_DIR=$(cd "$(dirname "$0")/../../../crates/design-records" && pwd)
source "$(dirname "$0")/../cargo-bin.sh"
DESIGN_RECORDS_BIN=$(cargo_bin "$DESIGN_RECORDS_DIR" design-records) || exit 1
PATH="${DESIGN_RECORDS_BIN%/*}:$PATH"
export PATH

# worktree-add などは claude-hooks script に移した（ADR-0087）。ブランチでビルドしたバイナリで確かめる
source "$(dirname "$0")/../claude-hooks-bin.sh"
source "$(dirname "$0")/../lib.sh"

# gh を呼ばれたら失敗する状態を既定にする（呼ばれないことの検証にもなる）
make_fake_gh ''

# ===========================================================================
# worktree-add.sh
# ===========================================================================

REPO="$TEST_ROOT/wt/app"
make_repo "$REPO"
make_remote "$REPO"
cd "$REPO" || exit 1

it "worktree-add: 新規ブランチを ../<repo>-<branch> に作る（/ は - に変換）"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/login)
assert_eq 0 $?
assert_contains "$out" "WORKTREE: $TEST_ROOT/wt/app-feat-login"
assert_contains "$out" "CREATED_BRANCH: yes"
assert_eq "feat/login" "$(git -C "$TEST_ROOT/wt/app-feat-login" branch --show-current)"

it "worktree-add: 既存ブランチならそれをチェックアウトする"
git branch fix/typo
out=$("$SCRIPTS_DIR/worktree-add.sh" fix/typo)
assert_contains "$out" "CREATED_BRANCH: no"
assert_eq "fix/typo" "$(git -C "$TEST_ROOT/wt/app-fix-typo" branch --show-current)"

it "worktree-add: リモートにだけあるブランチは追跡ブランチとして作る"
git -C "$TEST_ROOT/wt/app-feat-login" push -q -u origin feat/login
git worktree remove "$TEST_ROOT/wt/app-feat-login"
git branch -D -q feat/login
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/login)
assert_eq "feat/login" "$(git -C "$TEST_ROOT/wt/app-feat-login" branch --show-current)"
assert_eq "origin/feat/login" "$(git -C "$TEST_ROOT/wt/app-feat-login" rev-parse --abbrev-ref '@{u}')"

# 別のセッションが origin/main を進めた状態を作る（手元の追跡ブランチは古いまま）
advance_origin_main() {
  local repo="$1" other="$1.other"
  rm -rf "$other"
  git clone -q "$repo.git" "$other"
  commit_file "$other" "$2" "feat: advance"
  git -C "$other" push -q origin main
  git -C "$other" rev-parse HEAD
}

GH_REPO_DIR="$TEST_ROOT/wt/ghapp"
make_repo "$GH_REPO_DIR"
make_remote "$GH_REPO_DIR" github
cd "$GH_REPO_DIR" || exit 1

it "worktree-add: GitHub リモートがあれば base を決める前に fetch し、進んだ origin/main から作る"
NEW=$(advance_origin_main "$GH_REPO_DIR" moved.txt)
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/fresh)
assert_eq 0 $?
assert_contains "$out" "BASE: origin/main"
assert_eq "$NEW" "$(git -C "$TEST_ROOT/wt/ghapp-feat-fresh" rev-parse HEAD)"

it "worktree-add: 今のブランチの上流が別のリモートでも origin を fetch する"
git init -q --bare "$GH_REPO_DIR.up.git"
git remote add up "$GH_REPO_DIR.up.git"
git push -q up main
git branch -q --set-upstream-to=up/main main
NEW=$(advance_origin_main "$GH_REPO_DIR" moved3.txt)
"$SCRIPTS_DIR/worktree-add.sh" feat/upstream-other >/dev/null
assert_eq "$NEW" "$(git -C "$TEST_ROOT/wt/ghapp-feat-upstream-other" rev-parse HEAD)"
git branch -q --unset-upstream main

it "worktree-add: GitHub リモートがなければ fetch しない"
cd "$REPO" || exit 1
NEW=$(advance_origin_main "$REPO" moved2.txt)
"$SCRIPTS_DIR/worktree-add.sh" feat/nofetch >/dev/null
assert_ne "$NEW" "$(git -C "$TEST_ROOT/wt/app-feat-nofetch" rev-parse HEAD)"

it "worktree-add: GitHub リモートへの fetch に失敗したら、古い base で進まず worktree を作らずに失敗する"
cd "$GH_REPO_DIR" || exit 1
git remote set-url origin "$TEST_ROOT/wt/no-such-remote.git"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/offline 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: fetch に失敗"
assert_file_missing "$TEST_ROOT/wt/ghapp-feat-offline"
git remote set-url origin "$GH_REPO_DIR.git"
cd "$REPO" || exit 1

it "worktree-add: 作成先が既にあればエラー"
"$SCRIPTS_DIR/worktree-add.sh" feat/login >/dev/null 2>&1
assert_eq 1 $?

it "worktree-add: --carry-changes で未コミットの変更（未追跡含む）を worktree 側へ移す"
echo modified >> README.md
echo new > new.txt
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/carry --carry-changes)
assert_eq 0 $?
assert_eq "" "$(git status --porcelain)"
assert_contains "$(git -C "$TEST_ROOT/wt/app-feat-carry" status --porcelain)" " M README.md"
assert_contains "$(git -C "$TEST_ROOT/wt/app-feat-carry" status --porcelain)" "?? new.txt"

it "worktree-add: リポジトリのサブディレクトリから実行しても親ディレクトリに作る"
mkdir -p sub && cd sub || exit 1
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/from-sub)
assert_contains "$out" "WORKTREE: $TEST_ROOT/wt/app-feat-from-sub"
cd "$REPO" || exit 1

it "worktree-add: 新しいブランチは今の HEAD ではなく既定ブランチ（origin/main）から作り、上流を設定しない"
# 作業中のブランチの未完了のコミットを別のトピックのブランチに持ち込まない
git switch -q -c feat/wip
commit_file "$REPO" "wip.txt" "feat: wip"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/other)
assert_eq 0 $?
assert_contains "$out" "BASE: origin/main"
assert_eq "$(git rev-parse origin/main)" "$(git -C "$TEST_ROOT/wt/app-feat-other" rev-parse HEAD)"
# 上流が origin/main だと、引数なしの git push が main 宛てとして扱われる
assert_eq "" "$(git -C "$TEST_ROOT/wt/app-feat-other" rev-parse --abbrev-ref '@{u}' 2>/dev/null)"

it "worktree-add: --from で起点を明示できる（--from HEAD は今のブランチの続き）"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/continue --from HEAD)
assert_eq 0 $?
assert_contains "$out" "BASE: HEAD"
assert_eq "$(git rev-parse feat/wip)" "$(git -C "$TEST_ROOT/wt/app-feat-continue" rev-parse HEAD)"

it "worktree-add: --from の ref が無ければエラーで、worktree を作らない"
"$SCRIPTS_DIR/worktree-add.sh" feat/nobase --from no-such-ref >/dev/null 2>&1
assert_eq 1 $?
assert_file_missing "$TEST_ROOT/wt/app-feat-nobase"

it "worktree-add: 既存のブランチに --from を付けたらエラー（起点は新しいブランチにだけ効く）"
git branch fix/exists main
"$SCRIPTS_DIR/worktree-add.sh" fix/exists --from HEAD >/dev/null 2>&1
assert_eq 1 $?
assert_file_missing "$TEST_ROOT/wt/app-fix-exists"

it "worktree-add: origin/HEAD があればそれを既定ブランチとする"
git push -q origin main:trunk
git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/trunk
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/on-trunk)
assert_contains "$out" "BASE: origin/trunk"
git symbolic-ref --delete refs/remotes/origin/HEAD
git switch -q main

LOCAL="$TEST_ROOT/wt/local"
make_repo "$LOCAL"
cd "$LOCAL" || exit 1

it "worktree-add: リモートが無ければローカルの main から作る"
git switch -q -c feat/wip
commit_file "$LOCAL" "wip.txt" "feat: wip"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/other)
assert_contains "$out" "BASE: main"
assert_eq "$(git rev-parse main)" "$(git -C "$TEST_ROOT/wt/local-feat-other" rev-parse HEAD)"

NOMAIN="$TEST_ROOT/wt/nomain"
mkdir -p "$NOMAIN"
git -C "$NOMAIN" init -q -b work
commit_file "$NOMAIN" "a.txt" "chore: init"
cd "$NOMAIN" || exit 1

it "worktree-add: 既定ブランチが見つからなければエラーで、--from を案内する"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/x 2>&1)
assert_eq 1 $?
assert_contains "$out" "--from"
assert_file_missing "$TEST_ROOT/wt/nomain-feat-x"

# --- .worktreelink: メイン worktree の git で無視されたパスを共有する ---

# setup_share_repo <dir> <gitignore> <worktreelink>: 2 つのファイルを main にコミットしたリポジトリを作る
setup_share_repo() {
  local repo="$1"
  make_repo "$repo"
  printf '%b' "$2" > "$repo/.gitignore"
  printf '%b' "$3" > "$repo/.worktreelink"
  git -C "$repo" add .gitignore .worktreelink
  git -C "$repo" commit -q -m "chore: share"
}

REPO="$TEST_ROOT/share1/app"
setup_share_repo "$REPO" '/references\n/data/cache\n' '# 共有する\n\nreferences\ndata/cache/\n'
mkdir -p "$REPO/references" "$REPO/data/cache"
echo endf > "$REPO/references/n.endf"
cd "$REPO" || exit 1

it "worktree-add: .worktreelink のパスを、メイン worktree の同じパスへの絶対パスの symlink にする"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/share)
assert_eq 0 $?
assert_eq "$REPO/references" "$(readlink "$TEST_ROOT/share1/app-feat-share/references")"
assert_eq "$REPO/data/cache" "$(readlink "$TEST_ROOT/share1/app-feat-share/data/cache")"
assert_contains "$out" "SHARED: references"
assert_contains "$out" "SHARED: data/cache"
assert_eq "endf" "$(cat "$TEST_ROOT/share1/app-feat-share/references/n.endf")"

it "worktree-add: 共有した symlink は新しい worktree で未追跡ファイルに見えない"
assert_eq "" "$(git -C "$TEST_ROOT/share1/app-feat-share" status --porcelain)"

it "worktree-add: linked worktree から実行しても symlink の先はメイン worktree"
cd "$TEST_ROOT/share1/app-feat-share" || exit 1
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/share2)
assert_eq 0 $?
assert_eq "$REPO/references" "$(readlink "$TEST_ROOT/share1/app-feat-share2/references")"
cd "$REPO" || exit 1

it "worktree-add: メイン worktree にないパスは作らずに NOTE で通知する"
rm -rf "$REPO/data/cache"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/share-missing)
assert_eq 0 $?
assert_contains "$out" "NOTE:"
assert_contains "$out" "data/cache"
assert_not_contains "$out" "SHARED: data/cache"
assert_file_missing "$TEST_ROOT/share1/app-feat-share-missing/data/cache"
# 先の無い symlink は -e では見えない
assert_eq "no" "$([[ -L "$TEST_ROOT/share1/app-feat-share-missing/data/cache" ]] && echo yes || echo no)"
assert_contains "$out" "SHARED: references"

REPO="$TEST_ROOT/share2/app"
setup_share_repo "$REPO" 'other\n' 'references\n'
mkdir -p "$REPO/references"
cd "$REPO" || exit 1

it "worktree-add: git で無視されていないパスはエラーで止め、symlink を作らない"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/unignored 2>&1)
assert_eq 1 $?
assert_contains "$out" "references"
assert_file_missing "$TEST_ROOT/share2/app-feat-unignored/references"

REPO="$TEST_ROOT/share3/app"
setup_share_repo "$REPO" 'references/\n' 'references\n'
mkdir -p "$REPO/references"
cd "$REPO" || exit 1

it "worktree-add: ディレクトリにだけ一致するパターン（references/）は symlink を無視しないのでエラー"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/dir-pattern 2>&1)
assert_eq 1 $?
assert_file_missing "$TEST_ROOT/share3/app-feat-dir-pattern/references"

REPO="$TEST_ROOT/share4/app"
setup_share_repo "$REPO" '*\n!.gitignore\n!.worktreelink\n!README.md\n' '../outside\n'
cd "$REPO" || exit 1

it "worktree-add: .worktreelink のリポジトリの外を指すパスはエラー"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/outside 2>&1)
assert_eq 1 $?
assert_contains "$out" "要素を含むパスは使えません: ../outside"

it "worktree-add: .worktreelink の絶対パスはエラー"
printf '/abs\n' > .worktreelink && git commit -q -am "chore: abs"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/abs 2>&1)
assert_eq 1 $?
assert_contains "$out" "リテラルの相対パスではありません: /abs"

it "worktree-add: .worktreelink のワイルドカードはエラー（リテラルのパスだけを受け付ける）"
printf 'refs*\n' > .worktreelink && git commit -q -am "chore: glob"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/glob 2>&1)
assert_eq 1 $?
assert_contains "$out" "リテラルの相対パスではありません: refs*"

it "worktree-add: .worktreelink の ! で始まる行（.gitignore の否定）はエラー"
printf '!refs\n' > .worktreelink && git commit -q -am "chore: negate"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/negate 2>&1)
assert_eq 1 $?
assert_contains "$out" "リテラルの相対パスではありません: !refs"

it "worktree-add: .worktreelink の空の要素（a//b）はエラー"
printf 'a//b\n' > .worktreelink && git commit -q -am "chore: empty component"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/empty-component 2>&1)
assert_eq 1 $?
assert_contains "$out" "要素を含むパスは使えません: a//b"

it "worktree-add: .worktreelink の前後に空白のある行はエラー（空白を落として別の名前を共有しない）"
printf ' refs\n' > .worktreelink && git commit -q -am "chore: leading space"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/space 2>&1)
assert_eq 1 $?
assert_contains "$out" "前後に空白があります"

it "worktree-add: .worktreelink の空白だけの行は空行として読み飛ばす"
printf '  \n' > .worktreelink && git commit -q -am "chore: blank line"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/blank 2>&1)
assert_eq 0 $?

REPO="$TEST_ROOT/share6/app"
setup_share_repo "$REPO" '/references\n' 'references\nreferences/\n'
mkdir -p "$REPO/references/sub"
cd "$REPO" || exit 1

it "worktree-add: .worktreelink に同じパスが 2 度あればエラーで、メイン worktree の中に symlink を作らない"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/dup 2>&1)
assert_eq 1 $?
assert_contains "$out" "重なるパスがあります: references"
assert_file_missing "$TEST_ROOT/share6/app-feat-dup/references"
assert_eq "" "$(ls -A "$REPO/references/sub")"
assert_file_missing "$REPO/references/references"

it "worktree-add: .worktreelink に入れ子のパス（references と references/sub）があればエラー"
printf 'references\nreferences/sub\n' > .worktreelink && git commit -q -am "chore: nested"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/nested 2>&1)
assert_eq 1 $?
assert_contains "$out" "重なるパスがあります: references/sub"
assert_file_missing "$TEST_ROOT/share6/app-feat-nested/references"
assert_file_missing "$REPO/references/sub/sub"

it "worktree-add: 親が新しい worktree でディレクトリでないパスはエラーで、ほかのパスの symlink も作らない"
printf 'references\nREADME.md/x\n' > .worktreelink && git commit -q -am "chore: parent is a file"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/parent-file 2>&1)
assert_eq 1 $?
assert_contains "$out" "ディレクトリではありません: README.md/x"
assert_file_missing "$TEST_ROOT/share6/app-feat-parent-file/references"

REPO="$TEST_ROOT/share5/app"
make_repo "$REPO"
echo '/references' > "$REPO/.gitignore"
git -C "$REPO" add .gitignore && git -C "$REPO" commit -q -m "chore: ignore"
mkdir -p "$REPO/references"
cd "$REPO" || exit 1

it "worktree-add: .worktreelink がなければ何も共有しない"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/noshare)
assert_eq 0 $?
assert_not_contains "$out" "SHARED:"
assert_file_missing "$TEST_ROOT/share5/app-feat-noshare/references"

# symlink を作る途中で失敗したときに作った symlink を消すことは、claude-hooks の worktree_add.rs の単体テストが
# 確かめる（作り方を差し替えて失敗させる）

REPO="$TEST_ROOT/share7/app"
setup_share_repo "$REPO" '/foo\n' ':foo\n'
mkdir -p "$REPO/:foo"
cd "$REPO" || exit 1

it "worktree-add: .worktreelink の : で始まる行（pathspec の魔法で foo と判定される）はエラー"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/colon 2>&1)
assert_eq 1 $?
assert_contains "$out" "リテラルの相対パスではありません: :foo"
assert_file_missing "$TEST_ROOT/share7/app-feat-colon/:foo"

REPO="$TEST_ROOT/share8/app"
make_repo "$REPO"
commit_file "$REPO" references/tracked.txt "chore: track references"
git -C "$REPO" switch -q -c feat/untrack-base
git -C "$REPO" rm -q -r --cached references
printf '/references\n' > "$REPO/.gitignore"
printf 'references\n' > "$REPO/.worktreelink"
git -C "$REPO" add .gitignore .worktreelink
git -C "$REPO" commit -q -m "chore: ignore references"
git -C "$REPO" switch -q main
cd "$REPO" || exit 1

it "worktree-add: メイン worktree で追跡されているパスは共有せずエラー（書き込みがメインの変更になる）"
out=$("$SCRIPTS_DIR/worktree-add.sh" feat/untracked --from feat/untrack-base 2>&1)
assert_eq 1 $?
assert_contains "$out" "メイン worktree で git に追跡されています: references"
assert_file_missing "$TEST_ROOT/share8/app-feat-untracked/references"
cd "$REPO" || exit 1

# ===========================================================================
# rename-branch.sh
# ===========================================================================

REPO="$TEST_ROOT/rename/app"
make_repo "$REPO"
make_remote "$REPO" github
cd "$REPO" || exit 1

it "rename-branch: main では拒否する"
"$SCRIPTS_DIR/rename-branch.sh" feat/x >/dev/null 2>&1
assert_eq 1 $?

it "rename-branch: ローカルのみのブランチはそのままリネームする"
git switch -q -c feat/old
out=$("$SCRIPTS_DIR/rename-branch.sh" feat/new)
assert_eq 0 $?
assert_eq "feat/new" "$(git branch --show-current)"
assert_contains "$out" "REMOTE: none"

it "rename-branch: リモートにあるブランチは --remote なしでは止まる（exit 2）"
git push -q -u origin feat/new
"$SCRIPTS_DIR/rename-branch.sh" feat/newer >/dev/null 2>&1
assert_eq 2 $?
assert_eq "feat/new" "$(git branch --show-current)"

it "rename-branch: --remote でリモートも更新する（open PR がないとき）"
make_fake_gh '"pr view feat/new"*) echo "no pull requests found" >&2; exit 1 ;;'
out=$("$SCRIPTS_DIR/rename-branch.sh" feat/newer --remote)
assert_eq 0 $?
assert_eq "feat/newer" "$(git branch --show-current)"
assert_eq "" "$(git ls-remote --heads origin feat/new)"
assert_contains "$(git ls-remote --heads origin feat/newer)" "refs/heads/feat/newer"
assert_eq "origin/feat/newer" "$(git rev-parse --abbrev-ref '@{u}')"
assert_contains "$out" "REMOTE: updated"

it "rename-branch: open PR の head ブランチは --remote でもリネームしない（PR が閉じるため）"
make_fake_gh '"pr view feat/newer"*) echo OPEN ;;'
"$SCRIPTS_DIR/rename-branch.sh" feat/x --remote >/dev/null 2>&1
assert_eq 1 $?
assert_eq "feat/newer" "$(git branch --show-current)"

# ===========================================================================
# rename-plan.sh
# ===========================================================================

REPO="$TEST_ROOT/plan/app"
make_repo "$REPO"
cd "$REPO" || exit 1

it "rename-plan: docs/plans がなければ何もせず exit 0"
out=$("$SCRIPTS_DIR/rename-plan.sh" --list)
assert_eq 0 $?
assert_eq "" "$out"

mkdir -p docs/plans

# docs/plans はあるが .md が 1 つもない状態。*.md が展開されず ls が exit 2 を返し、
# pipefail + set -e でスクリプトごと落ちていた（git-branch スキルの読み込みが失敗した）
it "rename-plan: docs/plans が空でも --list は exit 0 で何も出さない"
out=$("$SCRIPTS_DIR/rename-plan.sh" --list)
assert_eq 0 $?
assert_eq "" "$out"

for n in 001_a 002_b 003_c; do echo "# $n" > "docs/plans/$n.md"; done
echo "# random plan" > docs/plans/optimized-cooking-mochi.md
git add docs && git commit -q -m "docs: plans"

it "rename-plan: --list は連番のない計画書だけを出す"
out=$("$SCRIPTS_DIR/rename-plan.sh" --list)
assert_eq "docs/plans/optimized-cooking-mochi.md" "$out"

it "rename-plan: ブランチ名から NNN_name.md を作り git mv してコミットする"
git switch -q -c refactor/skills-markdown-lint
out=$("$SCRIPTS_DIR/rename-plan.sh" refactor/skills-markdown-lint)
assert_eq 0 $?
assert_file_exists docs/plans/004_skills_markdown_lint.md
assert_file_missing docs/plans/optimized-cooking-mochi.md
assert_contains "$out" "COMMITTED: yes"
assert_contains "$(git log -1 --pretty=%s)" "docs: rename plan"
assert_eq "" "$(git status --porcelain)"

it "rename-plan: 対象がなければ何もせず exit 0"
out=$("$SCRIPTS_DIR/rename-plan.sh" refactor/skills-markdown-lint)
assert_eq 0 $?
assert_contains "$out" "NOTE"

it "rename-plan: 未追跡（gitignore 等）の計画書は mv だけ行いコミットしない"
echo "docs/plans/*.md" > .gitignore
echo "# ignored" > docs/plans/quiet-river.md
head=$(git rev-parse HEAD)
out=$("$SCRIPTS_DIR/rename-plan.sh" feat/ignored-plan)
assert_eq 0 $?
assert_file_exists docs/plans/005_ignored_plan.md
assert_contains "$out" "COMMITTED: no"
assert_eq "$head" "$(git rev-parse HEAD)"
rm .gitignore docs/plans/005_ignored_plan.md

it "rename-plan: ランダム名が複数あれば --file の指定を求めて exit 1"
echo a > docs/plans/alpha-bravo.md
echo b > docs/plans/charlie-delta.md
"$SCRIPTS_DIR/rename-plan.sh" feat/two >/dev/null 2>&1
assert_eq 1 $?
out=$("$SCRIPTS_DIR/rename-plan.sh" feat/two --file docs/plans/charlie-delta.md)
assert_eq 0 $?
assert_file_exists docs/plans/005_two.md
assert_file_exists docs/plans/alpha-bravo.md

# ===========================================================================
# git-info.sh
# ===========================================================================

REPO="$TEST_ROOT/info/app"
make_repo "$REPO"
make_remote "$REPO"
cd "$REPO" || exit 1
# 呼ばれないことを検証するため記録を空にしておく
make_fake_gh ''

it "git-info: 各セクションを見出しつきで出力する"
out=$("$SCRIPTS_DIR/git-info.sh")
assert_eq 0 $?
for h in "📍 現在のブランチ" "📝 未コミット変更" "📤 未プッシュコミット" "📦 stash" "🌳 worktree" "🔗 関連PR"; do
  assert_contains "$out" "$h"
done

it "git-info: 未プッシュコミットと未コミット変更を表示する"
git switch -q -c feat/x
git push -q -u origin feat/x
commit_file "$REPO" a.txt "feat: a"
echo dirty > dirty.txt
out=$("$SCRIPTS_DIR/git-info.sh")
assert_contains "$out" "feat: a"
assert_contains "$out" "?? dirty.txt"
rm dirty.txt

it "git-info: GitHub リモートがなければ gh を呼ばない"
assert_eq "" "$(fake_log gh)"

it "git-info: マージ済みブランチの worktree を検出して削除方法を示す"
git switch -q main
git branch -q feat/done
git worktree add -q "$TEST_ROOT/info/app-feat-done" feat/done
out=$("$SCRIPTS_DIR/git-info.sh")
assert_contains "$out" "マージ済みブランチのworktree"
assert_contains "$out" "app-feat-done (feat/done)"
git worktree remove "$TEST_ROOT/info/app-feat-done"
git branch -d -q feat/done

it "git-info: GitHub リモートがあれば gh pr status を表示する"
git remote add upstream https://github.com/example/app.git
make_fake_gh '"pr status"*) echo "PR_STATUS_OUTPUT" ;;'
out=$("$SCRIPTS_DIR/git-info.sh")
assert_contains "$out" "PR_STATUS_OUTPUT"

# ===========================================================================
# post-merge-cleanup.sh
# ===========================================================================

# gh の既定のリポジトリと -R のホストは、GH_REPO と GH_HOST でも決まる。テストを実行する人の環境によらないよう解除する
unset GH_REPO GH_HOST

setup_merged_branch() {
  # <root>/app に main と、main へマージ済みで origin にも存在する feat/x を用意し、
  # feat/x を <root>/app-feat-x の worktree にチェックアウトした状態を作る
  local root="$1" kind="${2:-local}"
  local repo="$root/app"
  make_repo "$repo"
  make_remote "$repo" "$kind"
  git -C "$repo" switch -q -c feat/x
  commit_file "$repo" a.txt "feat: a"
  git -C "$repo" push -q -u origin feat/x
  git -C "$repo" switch -q main
  git -C "$repo" merge -q --no-ff -m "Merge: feat/x" feat/x
  git -C "$repo" push -q origin main
  git -C "$repo" worktree add -q "$root/app-feat-x" feat/x
}

it "post-merge-cleanup: worktree・ローカル・リモートのブランチを削除し main を最新化する"
setup_merged_branch "$TEST_ROOT/cleanup1"
cd "$TEST_ROOT/cleanup1/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup1/app-feat-x"
assert_eq "" "$(git branch --list feat/x)"
assert_eq "" "$(git ls-remote --heads origin feat/x)"
assert_eq "main" "$(git branch --show-current)"
assert_contains "$out" "WORKTREE_REMOVED: $TEST_ROOT/cleanup1/app-feat-x"
assert_contains "$out" "LOCAL_BRANCH: deleted"
assert_contains "$out" "REMOTE_BRANCH: deleted"

it "post-merge-cleanup: worktree 側から実行しても動く（main 側へ移ってから削除）"
setup_merged_branch "$TEST_ROOT/cleanup2"
cd "$TEST_ROOT/cleanup2/app-feat-x" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup2/app-feat-x"
assert_eq "" "$(git -C "$TEST_ROOT/cleanup2/app" branch --list feat/x)"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 無関係な別のブランチの worktree から実行しても動く"
setup_merged_branch "$TEST_ROOT/cleanup7"
git -C "$TEST_ROOT/cleanup7/app" worktree add -q -b feat/other "$TEST_ROOT/cleanup7/app-feat-other"
cd "$TEST_ROOT/cleanup7/app-feat-other" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup7/app-feat-x"
assert_eq "" "$(git -C "$TEST_ROOT/cleanup7/app" branch --list feat/x)"
assert_eq "feat/other" "$(git branch --show-current)"
cd "$TEST_ROOT" || exit 1

# github_origin <repo> <url>: origin の URL を GitHub の <url> にし、git の読み書きは insteadOf でローカルの bare に向ける。
# insteadOf はほかのリモートの同じ URL も書き換え、git remote -v から github.com が消えるので、<url> は github の remote
# （example/<repo>）と違うものにする
github_origin() {
  git -C "$1" config "url.$1.git.insteadOf" "$2"
  git -C "$1" remote set-url origin "$2"
}

it "post-merge-cleanup: gh の既定のリポジトリにリモートブランチを head とする open PR があれば削除しない（fork から親への PR）"
# fork の clone: origin は fork、gh の既定のリポジトリは親（github の remote）。fork のブランチを head にした PR は親にある
setup_merged_branch "$TEST_ROOT/cleanup3" github
github_origin "$TEST_ROOT/cleanup3/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup3/app" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open"*) ;;
  "pr list --head feat/x --state open --json url --jq .[].url") echo https://github.com/example/app/pull/3 ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"

it "post-merge-cleanup: GitHub の push 先にも gh の既定のリポジトリにも open PR がなければリモートも削除する"
setup_merged_branch "$TEST_ROOT/cleanup4" github
github_origin "$TEST_ROOT/cleanup4/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup4/app" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open --json url --jq .[].url") ;;
  "pr list --head feat/x --state open --json url --jq .[].url") ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq "" "$(git ls-remote --heads origin feat/x)"
assert_contains "$out" "REMOTE_BRANCH: deleted"

it "post-merge-cleanup: push 先の GitHub のリポジトリ（gh の既定と違う）にリモートブランチを head とする open PR があれば削除しない"
setup_merged_branch "$TEST_ROOT/cleanup57" github
REPO="$TEST_ROOT/cleanup57/app"
# 取ってくるのは url（ローカルの bare）、消すのは pushurl の全部。残すので GitHub の pushurl には届かなくてよい
git -C "$REPO" remote set-url --add --push origin "$REPO.git"
git -C "$REPO" remote set-url --add --push origin https://github.com/fork-owner/app.git
git -C "$REPO" remote set-url --add --push origin https://github.com/other-owner/app.git
cd "$REPO" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open"*) ;;
  "pr list -R other-owner/app --head feat/x --state open --json url --jq .[].url") echo https://github.com/other-owner/app/pull/5 ;;
  "pr list --head feat/x --state open"*) ;;
  "pr list -R "*" --base feat/x --state open"*) ;;'
# -R の owner/name のホストは GH_HOST で決まるので、環境が GitHub Enterprise を指していても github.com を探す
out=$(GH_HOST=ghe.example "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"
assert_eq 2 "$(fake_log gh | grep -c -- '^pr list -R .* --head')"
assert_contains "$(fake_gh_repos)" "github.com/(unset)"

it "post-merge-cleanup: git remote -v に github.com が出なくても、消すリモートの設定の URL が GitHub なら head とする PR を探す"
# insteadOf がミラー（ここではローカルの bare）へ書き換える。gh の既定のリポジトリは git remote -v の GitHub の URL から
# 決まり（空の GH_REPO は使わない）、それが無いので、既定のリポジトリは探さない（探すと gh が失敗して、いつも残す）
REPO="$TEST_ROOT/cleanup58/app"
make_repo "$REPO"
make_remote "$REPO"
github_origin "$REPO" https://github.com/fork-owner/app.git
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
git -C "$REPO" push -q origin main
cd "$REPO" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open --json url --jq .[].url") echo https://github.com/fork-owner/app/pull/4 ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) ;;'
out=$(GH_REPO='' "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"

it "post-merge-cleanup: ホストを GitHub.com と書いた push 先でも head とする PR を探し、同じ PR は 1 件に数える"
setup_merged_branch "$TEST_ROOT/cleanup59"
REPO="$TEST_ROOT/cleanup59/app"
# gh の既定のリポジトリも GitHub.com の URL から決まり、push 先と同じリポジトリなので、同じ PR が両方から返る
git -C "$REPO" remote set-url --add --push origin https://GitHub.com/Fork-Owner/app.git
cd "$REPO" || exit 1
make_fake_gh '"pr list -R Fork-Owner/app --head feat/x --state open --json url --jq .[].url") echo https://github.com/Fork-Owner/app/pull/3 ;;
  "pr list --head feat/x --state open --json url --jq .[].url") echo https://github.com/Fork-Owner/app/pull/3 ;;
  "pr list -R Fork-Owner/app --base feat/x --state open"*) echo 12 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"

it "post-merge-cleanup: push 先で head とする open PR を確認できなければ削除しない"
setup_merged_branch "$TEST_ROOT/cleanup60" github
github_origin "$TEST_ROOT/cleanup60/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup60/app" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open"*) exit 1 ;;
  "pr list --head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR の有無を確認できない: gh pr list が失敗)"

it "post-merge-cleanup: 消すリモートが GitHub でなければ、それを base とする PR を探さず、gh の既定のリポジトリにも head とする PR が無ければ消す"
# origin はローカルの bare。そのブランチを消しても、GitHub の PR は閉じない
setup_merged_branch "$TEST_ROOT/cleanup56" github
cd "$TEST_ROOT/cleanup56/app" || exit 1
make_fake_gh '"pr list --head feat/x --state open --json url --jq .[].url") ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_contains "$out" "REMOTE_BRANCH: deleted"
assert_not_contains "$(fake_log gh)" "--base"

it "post-merge-cleanup: push 先を GitHub と読めなくても（ssh の Host の別名）、gh の既定のリポジトリに head とする PR があれば削除しない"
setup_merged_branch "$TEST_ROOT/cleanup62" github
github_origin "$TEST_ROOT/cleanup62/app" git@github-work:fork-owner/app.git
cd "$TEST_ROOT/cleanup62/app" || exit 1
make_fake_gh '"pr list --head feat/x --state open --json url --jq .[].url") echo https://github.com/example/app/pull/3 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"

it "post-merge-cleanup: GitHub のホストを含む別名（github.com-work）の push 先でも、gh の既定のリポジトリで head とする PR を探す"
# gh は ssh の設定から別名の実のホストを読む。github.com と読めないホストを含む URL でも、既定のリポジトリを探して残す側に倒す
setup_merged_branch "$TEST_ROOT/cleanup63"
REPO="$TEST_ROOT/cleanup63/app"
git -C "$REPO" remote set-url --add --push origin git@github.com-work:fork-owner/app.git
cd "$REPO" || exit 1
make_fake_gh '"pr list --head feat/x --state open --json url --jq .[].url") echo https://github.com/fork-owner/app/pull/3 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 1 件の head。"

it "post-merge-cleanup: pushurl が複数で、一部の push 先にブランチが無くても、どの push 先からも消えれば削除できたとする"
setup_merged_branch "$TEST_ROOT/cleanup61"
REPO="$TEST_ROOT/cleanup61/app"
git init -q --bare "$TEST_ROOT/cleanup61/mirror.git"
git -C "$REPO" remote set-url --add --push origin "$TEST_ROOT/cleanup61/mirror.git"
git -C "$REPO" remote set-url --add --push origin "$REPO.git"
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_eq "" "$(git ls-remote --heads origin feat/x)"
assert_contains "$out" "REMOTE_BRANCH: deleted"
assert_contains "$out" "NOTE: git push origin --delete feat/x は失敗したが"

it "post-merge-cleanup: リモートブランチを base とする open PR があれば削除せず、PR ごとに base の付け替えと削除のコマンドを示す"
setup_merged_branch "$TEST_ROOT/cleanup51" github
# fork の clone: ブランチは origin（fork）にあり、上の PR も fork にある。gh の既定のリポジトリ（github の remote）ではなく、
# 消すリモートのリポジトリを探す
github_origin "$TEST_ROOT/cleanup51/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup51/app" || exit 1
make_fake_gh '"pr list "*"--head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open --json number --jq .[].number") printf "12\n13\n" ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (open PR 2 件（#12, #13）の base。"
assert_contains "$out" "
  gh pr edit 12 --base main -R fork-owner/app
  gh pr edit 13 --base main -R fork-owner/app
  git push origin --delete feat/x"

it "post-merge-cleanup: base とする open PR を確認できなければ削除しない"
setup_merged_branch "$TEST_ROOT/cleanup52" github
github_origin "$TEST_ROOT/cleanup52/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup52/app" || exit 1
make_fake_gh '"pr list "*"--head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) exit 1 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (feat/x を base にした open PR の有無を確認できない: gh pr list が失敗)"

it "post-merge-cleanup: リモートの既定ブランチにまだ入っておらず、base とする PR もあれば、push の後に付け替えてから消すと示す"
# push していない main へ上の PR を付け替えると、上の PR の差分にこのブランチのコミットが入る。push の後に消すだけだと、
# 上の PR が閉じる
REPO="$TEST_ROOT/cleanup53/app"
make_repo "$REPO"
make_remote "$REPO" github
github_origin "$REPO" https://github.com/fork-owner/app.git
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
cd "$REPO" || exit 1
make_fake_gh '"pr list "*"--head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) echo 12 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (origin/main がブランチの先端をまだ含まない。open PR 1 件（#12）の base でもある。main を push し、"
assert_contains "$out" "
  gh pr edit 12 --base main -R fork-owner/app
  git push origin --delete feat/x"

it "post-merge-cleanup: 手元の main に無いコミットを持つリモートのブランチを残すときも、base とする PR を示す"
# 消す前に確かめるよう伝えるだけだと、要らないと決めて消したときに上の PR が閉じる
REPO="$TEST_ROOT/cleanup53-moved/app"
make_repo "$REPO"
make_remote "$REPO" github
github_origin "$REPO" https://github.com/fork-owner/app.git
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
git -C "$REPO" push -q origin main
OTHER="$TEST_ROOT/cleanup53-moved/other"
git clone -q -b feat/x "$(git -C "$REPO" remote get-url origin)" "$OTHER"
commit_file "$OTHER" c.txt "feat: c"
git -C "$OTHER" push -q origin feat/x
cd "$REPO" || exit 1
make_fake_gh '"pr list "*"--head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) echo 12 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept (origin/feat/x に main に無いコミットがある。"
assert_contains "$out" "open PR 1 件（#12）の base でもある"

it "post-merge-cleanup: push 先の URL（pushurl。複数なら全部）のリポジトリで base とする PR を探す"
setup_merged_branch "$TEST_ROOT/cleanup54" github
REPO="$TEST_ROOT/cleanup54/app"
# 取ってくるのは url（ローカルの bare）、消すのは pushurl の全部。残すので pushurl には届かなくてよい。大文字と小文字だけが
# 違う fork は同じリポジトリ。gh: は insteadOf で GitHub に書き換わる略記
git -C "$REPO" config url.https://github.com/.insteadOf gh:
git -C "$REPO" remote set-url --add --push origin "$REPO.git"
git -C "$REPO" remote set-url --add --push origin https://github.com/fork-owner/app.git
git -C "$REPO" remote set-url --add --push origin git@github.com:Fork-Owner/app.git
git -C "$REPO" remote set-url --add --push origin https://github.com/other-owner/app.git
git -C "$REPO" remote set-url --add --push origin gh:alias-owner/app
cd "$REPO" || exit 1
make_fake_gh '"pr list "*"--head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) echo 12 ;;
  "pr list -R other-owner/app --base feat/x --state open"*) echo 7 ;;
  "pr list -R alias-owner/app --base feat/x --state open"*) ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "open PR 2 件（fork-owner/app#12, other-owner/app#7）の base"
assert_contains "$out" "  gh pr edit 12 --base main -R fork-owner/app"
assert_contains "$out" "  gh pr edit 7 --base main -R other-owner/app"
assert_eq 1 "$(fake_log gh | grep -ci -- '-R fork-owner/app --base')"
assert_contains "$(fake_log gh)" "pr list -R alias-owner/app --base feat/x"

it "post-merge-cleanup: git remote -v に github.com が出なくても、消すリモートの設定の URL が GitHub なら base とする PR を探す"
# insteadOf の書き換えの前の URL も見る（書き換えた先がミラーなら残しすぎるが、閉じる側には倒れない）
REPO="$TEST_ROOT/cleanup55/app"
make_repo "$REPO"
make_remote "$REPO"
github_origin "$REPO" https://github.com/fork-owner/app.git
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
git -C "$REPO" push -q origin main
cd "$REPO" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state open"*) ;;
  "pr list -R fork-owner/app --base feat/x --state open"*) echo 12 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "  gh pr edit 12 --base main -R fork-owner/app"

it "post-merge-cleanup: リモートのないリポジトリ（/git-merge の後）でも worktree とブランチを片付ける"
REPO="$TEST_ROOT/cleanup6/app"
make_repo "$REPO"
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
git -C "$REPO" worktree add -q "$TEST_ROOT/cleanup6/app-feat-x" feat/x
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup6/app-feat-x"
assert_eq "" "$(git branch --list feat/x)"
assert_contains "$out" "REMOTE_BRANCH: none"

it "post-merge-cleanup: .worktreelink で共有した symlink が残る worktree も消し、メイン worktree の実体は残す"
REPO="$TEST_ROOT/cleanup9/app"
setup_share_repo "$REPO" '/references\n' 'references\n'
mkdir -p "$REPO/references"
echo endf > "$REPO/references/n.endf"
cd "$REPO" || exit 1
"$SCRIPTS_DIR/worktree-add.sh" feat/x >/dev/null
commit_file "$TEST_ROOT/cleanup9/app-feat-x" a.txt "feat: a"
git merge -q --no-ff -m "Merge: feat/x" feat/x
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup9/app-feat-x"
assert_eq "endf" "$(cat "$REPO/references/n.endf")"

it "post-merge-cleanup: リモートの既定ブランチにまだ入っていないブランチはリモートから消さない"
REPO="$TEST_ROOT/cleanup8/app"
make_repo "$REPO"
make_remote "$REPO"
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" merge -q --no-ff -m "Merge: feat/x" feat/x
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$(git ls-remote --heads origin feat/x)" "refs/heads/feat/x"
assert_contains "$out" "REMOTE_BRANCH: kept"
assert_eq "" "$(git branch --list feat/x)"

it "post-merge-cleanup: マージした記録の予約のタグをローカルとリモートから消し、マージしていない記録のタグは残す"
REPO="$TEST_ROOT/cleanup10/app"
make_repo "$REPO"
make_remote "$REPO"
cd "$REPO" || exit 1
git switch -q -c feat/x
design-records new use-a "a を使う" >/dev/null
git add docs && git commit -q -m "docs(adr): a"
git switch -q -c feat/y main
design-records new use-b "b を使う" >/dev/null
git add docs && git commit -q -m "docs(adr): b"
git switch -q main
git merge -q --no-ff -m "Merge: feat/x" feat/x
git push -q origin main
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "RESERVATIONS_RELEASED: adr-0001"
assert_eq "" "$(git tag --list adr-0001)"
assert_eq "" "$(git ls-remote --tags origin refs/tags/adr-0001)"
assert_eq "adr-0002" "$(git tag --list adr-0002)"
assert_contains "$(git ls-remote --tags origin refs/tags/adr-0002)" "refs/tags/adr-0002"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 予約のタグが無ければ prune を呼ばない"
setup_merged_branch "$TEST_ROOT/cleanup11"
cd "$TEST_ROOT/cleanup11/app" || exit 1
make_fake_tool design-records '"prune") exit 1 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "RESERVATIONS_RELEASED: none"
assert_eq "" "$(fake_log design-records)"
remove_fake_tool design-records
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 手元に無くても、origin に予約のタグ（ほかの clone が push したもの）があれば prune を呼ぶ"
setup_merged_branch "$TEST_ROOT/cleanup11b"
cd "$TEST_ROOT/cleanup11b/app" || exit 1
git tag -a adr-0001 -m use-a main && git push -q origin refs/tags/adr-0001 && git tag -d adr-0001 >/dev/null
make_fake_tool design-records '"prune") echo adr-0001; exit 0 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_eq "prune" "$(fake_log design-records)"
assert_contains "$out" "RESERVATIONS_RELEASED: adr-0001"
remove_fake_tool design-records
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 既定ブランチがほかのリモートを追っていても、origin にだけある予約のタグで prune を呼ぶ"
setup_merged_branch "$TEST_ROOT/cleanup11c"
cd "$TEST_ROOT/cleanup11c/app" || exit 1
git tag -a adr-0001 -m use-a main && git push -q origin refs/tags/adr-0001 && git tag -d adr-0001 >/dev/null
git init -q --bare "$TEST_ROOT/cleanup11c/upstream.git"
git remote add upstream "$TEST_ROOT/cleanup11c/upstream.git"
git push -q upstream main
git branch -q --set-upstream-to=upstream/main main
make_fake_tool design-records '"prune") echo adr-0001; exit 0 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_eq "prune" "$(fake_log design-records)"
assert_contains "$out" "RESERVATIONS_RELEASED: adr-0001"

it "post-merge-cleanup: origin に届かなければ、予約のタグを残して続ける（既定ブランチがほかのリモートを追うとき）"
git switch -q -c feat/z main && commit_file . z.txt "feat: z" && git switch -q main
git merge -q --no-ff -m "Merge: feat/z" feat/z && git push -q upstream main
git tag -a adr-0002 -m use-b main
git remote set-url origin "$TEST_ROOT/cleanup11c/gone.git"
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/z)
assert_eq 0 $?
assert_contains "$out" "RESERVATIONS_RELEASED: kept (origin に届かない"
assert_eq "adr-0002" "$(git tag --list adr-0002)"
remove_fake_tool design-records
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 予約のタグを解放できなければ ERROR を出し、ブランチを消さずに止まる"
setup_merged_branch "$TEST_ROOT/cleanup12"
cd "$TEST_ROOT/cleanup12/app" || exit 1
git tag -a adr-0001 -m use-a main
make_fake_tool design-records '"prune") echo "design-records: cannot reach origin" >&2; exit 1 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: 予約のタグを解放できません"
assert_contains "$(git branch --list feat/x)" "feat/x"
remove_fake_tool design-records
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: design-records が PATH に無ければ、予約のタグの解放を飛ばして続ける"
setup_merged_branch "$TEST_ROOT/cleanup13"
cd "$TEST_ROOT/cleanup13/app" || exit 1
git tag -a adr-0001 -m use-a main
out=$(PATH=$(minimal_path) "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x 2>&1)
assert_eq 0 $?
assert_contains "$out" "RESERVATIONS_RELEASED: skipped"
assert_eq "" "$(git branch --list feat/x)"
assert_eq "adr-0001" "$(git tag --list adr-0001)"
cd "$TEST_ROOT" || exit 1

# claude-sync の元のリポジトリ（ハーネス）に見立てる。post-merge-cleanup は同期のコマンド（claude-setup の crate か、
# 古いバージョンの claude-sync.sh。2 つ目の引数で選ぶ）の有無でそれを見分ける
setup_claude_sync_source() {
  setup_merged_branch "$1"
  commit_file "$1/app" "${2:-crates/claude-setup/Cargo.toml}" "chore: claude-setup"
  git -C "$1/app" push -q origin main
}

# rebuild する構成のリポジトリ（nixfiles）に見立てる。post-merge-cleanup は nix-rebuild.sh の有無でそれを見分ける
setup_rebuild_source() {
  setup_merged_branch "$1"
  commit_file "$1/app" modules/home/scripts/nix-rebuild.sh "chore: nix-rebuild"
  git -C "$1/app" push -q origin main
}

it "post-merge-cleanup: ハーネスで pull で crates の下（claude-hooks）が変われば、取り込む側の lock の更新と rebuild が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup14"
advance_origin_main "$TEST_ROOT/cleanup14/app" crates/claude-hooks/src/main.rs >/dev/null
cd "$TEST_ROOT/cleanup14/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
assert_contains "$out" "nix-rebuild update"
assert_not_contains "$out" "NOTE: rebuild が要る"
assert_not_contains "$out" "NOTE: claude-sync が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスでは、.claude の下と直下の CLAUDE.md（このリポジトリだけのもの）が変わっても NOTE を出さない"
setup_claude_sync_source "$TEST_ROOT/cleanup14b"
commit_file "$TEST_ROOT/cleanup14b/app" claude/CLAUDE.md "docs: claude"
git -C "$TEST_ROOT/cleanup14b/app" push -q origin main
advance_origin_main "$TEST_ROOT/cleanup14b/app" .claude/skills/harness-deploy/SKILL.md >/dev/null
advance_origin_main "$TEST_ROOT/cleanup14b/app" CLAUDE.md >/dev/null
cd "$TEST_ROOT/cleanup14b/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_not_contains "$out" "NOTE:"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で共通の辞書（crates/ja-terms/prh.yml）が変われば、claude-sync も NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup14d"
commit_file "$TEST_ROOT/cleanup14d/app" claude/CLAUDE.md "docs: claude"
git -C "$TEST_ROOT/cleanup14d/app" push -q origin main
advance_origin_main "$TEST_ROOT/cleanup14d/app" crates/ja-terms/prh.yml >/dev/null
cd "$TEST_ROOT/cleanup14d/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
assert_contains "$out" "NOTE: claude-sync が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で nix の下（モジュール）か claude-settings.json が変わっても、lock の更新と rebuild が要ると NOTE で通知する"
i=0
for path in nix/git-hooks.nix claude-settings.json; do
  i=$((i + 1))
  setup_claude_sync_source "$TEST_ROOT/cleanup48-$i"
  advance_origin_main "$TEST_ROOT/cleanup48-$i/app" "$path" >/dev/null
  cd "$TEST_ROOT/cleanup48-$i/app" || exit 1
  out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
  assert_eq 0 $?
  assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
  cd "$TEST_ROOT" || exit 1
done

it "post-merge-cleanup: 古い配置（modules/home/parts）の目印だけを持つリポジトリは、ハーネスと見分けない"
setup_claude_sync_source "$TEST_ROOT/cleanup49" modules/home/parts/claude-setup/Cargo.toml
advance_origin_main "$TEST_ROOT/cleanup49/app" claude/skills/x/SKILL.md >/dev/null
cd "$TEST_ROOT/cleanup49/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_not_contains "$out" "NOTE:"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリで pull で hosts の下が変われば、rebuild が要ると NOTE で通知する"
setup_rebuild_source "$TEST_ROOT/cleanup15"
advance_origin_main "$TEST_ROOT/cleanup15/app" hosts/r995/default.nix >/dev/null
cd "$TEST_ROOT/cleanup15/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリで pull で flake.nix が変われば、rebuild が要ると NOTE で通知する"
setup_rebuild_source "$TEST_ROOT/cleanup18"
advance_origin_main "$TEST_ROOT/cleanup18/app" flake.nix >/dev/null
cd "$TEST_ROOT/cleanup18/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリで pull で flake.lock が変われば、rebuild が要ると NOTE で通知する"
setup_rebuild_source "$TEST_ROOT/cleanup21"
advance_origin_main "$TEST_ROOT/cleanup21/app" flake.lock >/dev/null
cd "$TEST_ROOT/cleanup21/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリで pull で modules の下が変われば、rebuild が要ると NOTE で通知する"
setup_rebuild_source "$TEST_ROOT/cleanup40"
advance_origin_main "$TEST_ROOT/cleanup40/app" modules/slurm/common.nix >/dev/null
cd "$TEST_ROOT/cleanup40/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
assert_not_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリでは、.claude の下（プロジェクトの指示）が変わっても claude-sync の NOTE を出さない"
setup_rebuild_source "$TEST_ROOT/cleanup41"
advance_origin_main "$TEST_ROOT/cleanup41/app" .claude/CLAUDE.md >/dev/null
cd "$TEST_ROOT/cleanup41/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_not_contains "$out" "NOTE:"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 古い配置のハーネスが、crates へ移すコミットを pull すれば、lock の更新と rebuild が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup50" modules/home/parts/claude-setup/Cargo.toml
advance_origin_main "$TEST_ROOT/cleanup50/app" crates/claude-setup/Cargo.toml >/dev/null
cd "$TEST_ROOT/cleanup50/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で flake.lock が変われば、取り込む側の lock の更新と rebuild が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup42"
advance_origin_main "$TEST_ROOT/cleanup42/app" flake.lock >/dev/null
cd "$TEST_ROOT/cleanup42/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で flake.nix が変われば、取り込む側の lock の更新と rebuild が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup43"
advance_origin_main "$TEST_ROOT/cleanup43/app" flake.nix >/dev/null
cd "$TEST_ROOT/cleanup43/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: rebuild する構成のリポジトリで pull で secrets の下が変われば、rebuild が要ると NOTE で通知する"
setup_rebuild_source "$TEST_ROOT/cleanup44"
advance_origin_main "$TEST_ROOT/cleanup44/app" secrets/slurm/munge.key >/dev/null
cd "$TEST_ROOT/cleanup44/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
cd "$TEST_ROOT" || exit 1

# ハーネスを分ける前の nixfiles は、claude-sync.sh と nix-rebuild.sh の両方を持つ。自分で rebuild するので、取り込む側の
# lock の更新でなく rebuild を通知し、.claude は claude-sync を通知する
it "post-merge-cleanup: claude-sync.sh と nix-rebuild.sh の両方を持つリポジトリでは、hosts の変更に rebuild、.claude の変更に claude-sync を通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup45" modules/home/scripts/claude-sync.sh
commit_file "$TEST_ROOT/cleanup45/app" modules/home/scripts/nix-rebuild.sh "chore: nix-rebuild"
git -C "$TEST_ROOT/cleanup45/app" push -q origin main
advance_origin_main "$TEST_ROOT/cleanup45/app" hosts/r995/default.nix >/dev/null
cd "$TEST_ROOT/cleanup45/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: rebuild が要る"
assert_not_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: claude-sync.sh と nix-rebuild.sh の両方を持つリポジトリでは、.claude の変更に、そのリポジトリを元にした claude-sync を通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup46" modules/home/scripts/claude-sync.sh
commit_file "$TEST_ROOT/cleanup46/app" modules/home/scripts/nix-rebuild.sh "chore: nix-rebuild"
git -C "$TEST_ROOT/cleanup46/app" push -q origin main
advance_origin_main "$TEST_ROOT/cleanup46/app" .claude/skills/x/SKILL.md >/dev/null
cd "$TEST_ROOT/cleanup46/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: claude-sync が要る"
# 引数なしの claude-sync は既定の clone を読むので、pull したこのリポジトリを元に渡す形で示す
assert_contains "$out" "claude-sync $TEST_ROOT/cleanup46/app"
assert_not_contains "$out" "lock を進める前に rebuild"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で claude の下が変われば、claude-sync が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup16"
advance_origin_main "$TEST_ROOT/cleanup16/app" claude/skills/x/SKILL.md >/dev/null
cd "$TEST_ROOT/cleanup16/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: claude-sync が要る"
# 引数なしの claude-sync は既定の clone を読むので、pull したこのリポジトリを元に渡す形で示す
assert_contains "$out" "claude-sync $TEST_ROOT/cleanup16/app"
# claude-sync で入れても、lock を進める前の rebuild は lock が固定した古いバージョンを再配布する
assert_contains "$out" "lock を進める前に rebuild"
assert_not_contains "$out" "NOTE: rebuild が要る"
assert_not_contains "$out" "NOTE: lock の更新と rebuild が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: pull で claude の下のどこ（tests）が変わっても、claude-sync が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup19"
advance_origin_main "$TEST_ROOT/cleanup19/app" claude/tests/x.sh >/dev/null
cd "$TEST_ROOT/cleanup19/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: claude-sync が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で config の下（~/.config に配布する設定）が変われば、claude-sync が要ると NOTE で通知する"
setup_claude_sync_source "$TEST_ROOT/cleanup47"
advance_origin_main "$TEST_ROOT/cleanup47/app" config/markdownlint/config >/dev/null
cd "$TEST_ROOT/cleanup47/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "NOTE: claude-sync が要る"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスで pull で crates、nix、claude-settings.json、flake、claude、config のどれも変わらなければ NOTE を出さない"
setup_claude_sync_source "$TEST_ROOT/cleanup17"
advance_origin_main "$TEST_ROOT/cleanup17/app" docs/x.md >/dev/null
cd "$TEST_ROOT/cleanup17/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_not_contains "$out" "NOTE:"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ハーネスでも rebuild する構成でもないリポジトリでは、.claude の下が変わっても NOTE を出さない"
setup_merged_branch "$TEST_ROOT/cleanup20"
advance_origin_main "$TEST_ROOT/cleanup20/app" .claude/skills/x/SKILL.md >/dev/null
cd "$TEST_ROOT/cleanup20/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_not_contains "$out" "NOTE:"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 未マージのブランチは削除せず失敗する"
REPO="$TEST_ROOT/cleanup5/app"
make_repo "$REPO"
make_remote "$REPO"
git -C "$REPO" switch -q -c feat/unmerged
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" switch -q main
cd "$REPO" || exit 1
"$SCRIPTS_DIR/post-merge-cleanup.sh" feat/unmerged >/dev/null 2>&1
assert_eq 1 $?
assert_contains "$(git branch --list feat/unmerged)" "feat/unmerged"

it "post-merge-cleanup: 未マージのブランチは worktree もブランチも消さずに ERROR で止まる"
REPO="$TEST_ROOT/cleanup22/app"
make_repo "$REPO"
make_remote "$REPO"
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" push -q -u origin feat/x
git -C "$REPO" switch -q main
git -C "$REPO" worktree add -q "$TEST_ROOT/cleanup22/app-feat-x" feat/x
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: feat/x は main にまだマージされていません"
assert_not_contains "$out" "WORKTREE_REMOVED"
assert_file_exists "$TEST_ROOT/cleanup22/app-feat-x"
assert_contains "$(git branch --list feat/x)" "feat/x"

it "post-merge-cleanup: マージの途中（MERGE_HEAD あり）でも worktree もブランチも消さずに止まり、途中であることを示す"
REPO="$TEST_ROOT/cleanup23/app"
make_repo "$REPO"
git -C "$REPO" switch -q -c feat/x
commit_file "$REPO" a.txt "feat: a"
git -C "$REPO" switch -q main
git -C "$REPO" worktree add -q "$TEST_ROOT/cleanup23/app-feat-x" feat/x
git -C "$REPO" merge -q --no-ff --no-commit feat/x
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: feat/x は main にまだマージされていません"
assert_contains "$out" "MERGE_HEAD"
assert_contains "$out" "git merge --abort"
assert_file_exists "$TEST_ROOT/cleanup23/app-feat-x"
assert_contains "$(git branch --list feat/x)" "feat/x"

it "post-merge-cleanup: ローカルの main がまだ pull されていなくても、origin/main にマージ済みなら片付ける"
setup_merged_branch "$TEST_ROOT/cleanup24"
cd "$TEST_ROOT/cleanup24/app" || exit 1
git reset -q --hard HEAD~1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_file_missing "$TEST_ROOT/cleanup24/app-feat-x"
assert_eq "" "$(git branch --list feat/x)"

it "post-merge-cleanup: origin/main を fetch できなければ、fetch の失敗を添えて何も消さずに止まる"
setup_merged_branch "$TEST_ROOT/cleanup25"
cd "$TEST_ROOT/cleanup25/app" || exit 1
git reset -q --hard HEAD~1
git remote set-url origin "$TEST_ROOT/cleanup25/missing.git"
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x 2>&1)
assert_eq 1 $?
assert_contains "$out" "origin の fetch に失敗した"
assert_file_exists "$TEST_ROOT/cleanup25/app-feat-x"
assert_contains "$(git branch --list feat/x)" "feat/x"

# gh pr merge --delete-branch の後を作る: worktree とローカルのブランチを消し（gh は git branch -D）、リモートのブランチを
# API で消した（手元のリモート追跡の ref は残る）状態
gh_merged_and_deleted() {
  local root="$1"
  git -C "$root/app" worktree remove "$root/app-feat-x"
  git -C "$root/app" branch -D -q feat/x
  git -C "$root/app.git" update-ref -d refs/heads/feat/x
}

it "post-merge-cleanup: ブランチの痕跡がどこにも無ければ（別のリポジトリのブランチ名）、何もせずに ERROR で止まり、調べたリポジトリと修正方法を示す"
make_fake_gh ''
setup_merged_branch "$TEST_ROOT/cleanup26"
advance_origin_main "$TEST_ROOT/cleanup26/app" moved.txt >/dev/null
cd "$TEST_ROOT/cleanup26/app" || exit 1
git tag -a adr-0001 -m use-a main
BEFORE=$(git rev-parse main)
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: docs/other-repo の痕跡"
assert_contains "$out" "$TEST_ROOT/cleanup26/app"
assert_contains "$out" "cd <そのリポジトリ> &&"
assert_not_contains "$out" "WORKTREE_REMOVED"
assert_not_contains "$out" "RESERVATIONS_RELEASED"
assert_eq "$BEFORE" "$(git rev-parse main)"
assert_file_exists "$TEST_ROOT/cleanup26/app-feat-x"
assert_eq "adr-0001" "$(git tag --list adr-0001)"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: リモートの無いリポジトリでも、ブランチの痕跡が無ければ ERROR で止まる"
REPO="$TEST_ROOT/cleanup27/app"
make_repo "$REPO"
cd "$REPO" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/nowhere 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: feat/nowhere の痕跡"
assert_contains "$out" "$REPO"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: gh pr merge --delete-branch の後（リモート追跡の ref だけ残る）は片付けを続け、ref を prune する"
setup_merged_branch "$TEST_ROOT/cleanup28"
gh_merged_and_deleted "$TEST_ROOT/cleanup28"
cd "$TEST_ROOT/cleanup28/app" || exit 1
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "LOCAL_BRANCH: none"
assert_contains "$out" "REMOTE_BRANCH: none"
assert_eq "" "$(git for-each-ref refs/remotes/origin/feat/x)"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: リモートのブランチだけ残っていれば、それを消す"
setup_merged_branch "$TEST_ROOT/cleanup29"
cd "$TEST_ROOT/cleanup29/app" || exit 1
git worktree remove "$TEST_ROOT/cleanup29/app-feat-x"
git branch -D -q feat/x
git update-ref -d refs/remotes/origin/feat/x
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "REMOTE_BRANCH: deleted"
assert_eq "" "$(git ls-remote --heads origin feat/x)"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: GitHub リモートで、手元にもリモートにも無くても、そのブランチを head とするマージ済みの PR があれば片付けを続ける"
setup_merged_branch "$TEST_ROOT/cleanup30" github
gh_merged_and_deleted "$TEST_ROOT/cleanup30"
cd "$TEST_ROOT/cleanup30/app" || exit 1
# ほかのセッションの fetch --prune がリモート追跡の ref を先に消した
git fetch -q --prune origin
make_fake_gh '"pr list --head feat/x --state merged"*) echo https://github.com/example/app/pull/7 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
# 同じ名前の古い PR（別のリポジトリのブランチ名と重なったもの）でも通るので、どの PR を痕跡にしたかを呼ぶ側に見せる
assert_contains "$out" "NOTE: feat/x"
assert_contains "$out" "https://github.com/example/app/pull/7"
assert_contains "$out" "RESERVATIONS_RELEASED: none"
assert_contains "$out" "LOCAL_BRANCH: none"
assert_contains "$out" "REMOTE_BRANCH: none"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: GitHub リモートで、痕跡もマージ済みの PR も無ければ ERROR で止まる"
setup_merged_branch "$TEST_ROOT/cleanup31" github
cd "$TEST_ROOT/cleanup31/app" || exit 1
make_fake_gh '"pr list --head docs/other-repo --state merged"*) ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: docs/other-repo の痕跡"
assert_contains "$out" "マージ済みの PR"
assert_file_exists "$TEST_ROOT/cleanup31/app-feat-x"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: GitHub リモートで、痕跡が無く gh でマージ済みの PR を確かめられなければ、理由を添えて ERROR で止まる"
setup_merged_branch "$TEST_ROOT/cleanup32" github
cd "$TEST_ROOT/cleanup32/app" || exit 1
make_fake_gh '"pr list --head docs/other-repo --state merged"*) echo "HTTP 401" >&2; exit 1 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "gh pr list が失敗"
assert_contains "$out" "HTTP 401"
assert_file_exists "$TEST_ROOT/cleanup32/app-feat-x"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 手元にもリモートにも無くても、push 先のリポジトリ（gh の既定と違う）にマージ済みの PR があれば片付けを続ける"
setup_merged_branch "$TEST_ROOT/cleanup64" github
github_origin "$TEST_ROOT/cleanup64/app" https://github.com/fork-owner/app.git
gh_merged_and_deleted "$TEST_ROOT/cleanup64"
cd "$TEST_ROOT/cleanup64/app" || exit 1
git fetch -q --prune origin
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state merged --json url --jq .[].url") echo https://github.com/fork-owner/app/pull/8 ;;
  "pr list --head feat/x --state merged --json url --jq .[].url") ;;'
# -R の owner/name のホストは GH_HOST で決まるので、環境が GitHub Enterprise を指していても github.com を探す
out=$(GH_HOST=ghe.example "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "https://github.com/fork-owner/app/pull/8"
assert_contains "$out" "LOCAL_BRANCH: none"
assert_contains "$(fake_gh_repos)" "github.com/(unset)"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: git remote -v に github.com が出なくても（insteadOf）、push 先の設定の URL が GitHub ならマージ済みの PR を探す"
setup_merged_branch "$TEST_ROOT/cleanup65"
github_origin "$TEST_ROOT/cleanup65/app" https://github.com/fork-owner/app.git
gh_merged_and_deleted "$TEST_ROOT/cleanup65"
cd "$TEST_ROOT/cleanup65/app" || exit 1
git fetch -q --prune origin
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state merged --json url --jq .[].url") echo https://github.com/fork-owner/app/pull/9 ;;'
out=$(GH_REPO='' "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "https://github.com/fork-owner/app/pull/9"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: ホストを GitHub.com と書いた push 先でも、マージ済みの PR を探す"
setup_merged_branch "$TEST_ROOT/cleanup66"
git -C "$TEST_ROOT/cleanup66/app" remote set-url --add --push origin https://GitHub.com/Fork-Owner/app.git
gh_merged_and_deleted "$TEST_ROOT/cleanup66"
cd "$TEST_ROOT/cleanup66/app" || exit 1
git fetch -q --prune origin
make_fake_gh '"pr list -R Fork-Owner/app --head feat/x --state merged --json url --jq .[].url") echo https://github.com/Fork-Owner/app/pull/10 ;;
  "pr list --head feat/x --state merged --json url --jq .[].url") ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "https://github.com/Fork-Owner/app/pull/10"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: push 先にも gh の既定のリポジトリにもマージ済みの PR が無ければ ERROR で止まる"
setup_merged_branch "$TEST_ROOT/cleanup67" github
github_origin "$TEST_ROOT/cleanup67/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup67/app" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head docs/other-repo --state merged --json url --jq .[].url") ;;
  "pr list --head docs/other-repo --state merged --json url --jq .[].url") ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "ERROR: docs/other-repo の痕跡"
assert_contains "$out" "マージ済みの PR"
assert_eq 2 "$(fake_log gh | grep -c -- '--state merged')"
assert_file_exists "$TEST_ROOT/cleanup67/app-feat-x"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: push 先で gh pr list が失敗しても、gh の既定のリポジトリにマージ済みの PR があれば片付けを続ける"
setup_merged_branch "$TEST_ROOT/cleanup68" github
github_origin "$TEST_ROOT/cleanup68/app" https://github.com/fork-owner/app.git
gh_merged_and_deleted "$TEST_ROOT/cleanup68"
cd "$TEST_ROOT/cleanup68/app" || exit 1
git fetch -q --prune origin
make_fake_gh '"pr list -R fork-owner/app --head feat/x --state merged"*) echo "HTTP 404" >&2; exit 1 ;;
  "pr list --head feat/x --state merged --json url --jq .[].url") echo https://github.com/example/app/pull/11 ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "https://github.com/example/app/pull/11"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: push 先で gh pr list が失敗し、gh の既定のリポジトリにもマージ済みの PR が無ければ、理由を添えて ERROR で止まる"
setup_merged_branch "$TEST_ROOT/cleanup69" github
github_origin "$TEST_ROOT/cleanup69/app" https://github.com/fork-owner/app.git
cd "$TEST_ROOT/cleanup69/app" || exit 1
make_fake_gh '"pr list -R fork-owner/app --head docs/other-repo --state merged"*) echo "HTTP 404" >&2; exit 1 ;;
  "pr list --head docs/other-repo --state merged --json url --jq .[].url") ;;'
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "gh pr list が失敗"
assert_contains "$out" "HTTP 404"
assert_file_exists "$TEST_ROOT/cleanup69/app-feat-x"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: push 先の URL を GitHub のリポジトリと読めず、gh の既定のリポジトリも無ければ、痕跡が無いとせず理由を添えて ERROR で止まる"
# insteadOf がローカルの bare へ書き換えるので git remote -v に github.com が出ず、gh の既定のリポジトリは決まらない
setup_merged_branch "$TEST_ROOT/cleanup70"
github_origin "$TEST_ROOT/cleanup70/app" https://github.com/fork-owner
cd "$TEST_ROOT/cleanup70/app" || exit 1
make_fake_gh ''
out=$(GH_REPO='' "$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "GitHub のリポジトリを読めない"
assert_eq "" "$(fake_log gh)"
assert_file_exists "$TEST_ROOT/cleanup70/app-feat-x"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: GitHub のリモートが無くても、GH_REPO（gh の既定のリポジトリ）にマージ済みの PR があれば片付けを続ける"
# 段階 5 の head の確認と同じく、gh の既定のリポジトリは GH_REPO でも決まる
setup_merged_branch "$TEST_ROOT/cleanup71"
gh_merged_and_deleted "$TEST_ROOT/cleanup71"
cd "$TEST_ROOT/cleanup71/app" || exit 1
git fetch -q --prune origin
make_fake_gh '"pr list --head feat/x --state merged --json url --jq .[].url") echo https://github.com/example/app/pull/12 ;;'
out=$(GH_REPO=example/app "$SCRIPTS_DIR/post-merge-cleanup.sh" feat/x)
assert_eq 0 $?
assert_contains "$out" "https://github.com/example/app/pull/12"
assert_contains "$(fake_gh_repos)" "(unset)/example/app"
cd "$TEST_ROOT" || exit 1

it "post-merge-cleanup: 手元に痕跡が無くリモートに届かなければ、確かめられないとして ERROR で止まる"
setup_merged_branch "$TEST_ROOT/cleanup33"
cd "$TEST_ROOT/cleanup33/app" || exit 1
git remote set-url origin "$TEST_ROOT/cleanup33/missing.git"
out=$("$SCRIPTS_DIR/post-merge-cleanup.sh" docs/other-repo 2>&1)
assert_eq 1 $?
assert_contains "$out" "git ls-remote が失敗"
assert_file_exists "$TEST_ROOT/cleanup33/app-feat-x"
cd "$TEST_ROOT" || exit 1

finish
