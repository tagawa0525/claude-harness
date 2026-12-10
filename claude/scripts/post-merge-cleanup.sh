#!/bin/sh
# post-merge-cleanup.sh — PR マージ後（または /git-merge の後）にブランチと worktree を片付ける。実装は claude-hooks script
# post-merge-cleanup（Rust にして Windows でも動かす）。スキルの文はこのスクリプトの名前とパスで呼ぶので、ファイルは
# 残して呼ぶ
#
# Usage: post-merge-cleanup.sh <branch> [<マージの前の既定ブランチ>]
#   第 2 引数は 2 の NOTE の差の起点。/git-merge は手元で main を進めてから呼ぶので、pull の前後だけを見ると差が空になる。
#   渡すときは、既定ブランチの祖先のコミット（/git-merge は マージコミットの HEAD^1）。省くと pull の前の HEAD
#
# 順に行う（gh-pr-merge スキルの「クリーンアップ」）:
#   -. （0 の前）cwd のリポジトリに <branch> の痕跡が無ければ、何も変えずに ERROR で止まる（別のリポジトリの
#      ブランチ名を渡すと、none を並べて 0 で終わり、そのリポジトリの 更新と予約のタグの prune だけが走る）。
#      痕跡は、ローカルのブランチ（チェックアウトした worktree を含む）、リモート追跡の ref、リモートのブランチ、
#      そのブランチを head とするマージ済みの PR（5 の head とする PR と同じく、push 先の GitHub のリポジトリと
#      gh の既定のリポジトリで探す）。gh pr merge --delete-branch はローカルと
#      リモートのブランチを消し、リモート追跡の ref もほかのセッションの fetch --prune で消えうるので、
#      マージ済みの PR まで見ないと、gh の後の正当な呼び出しを止める。確かめられない（リモートに届かない、
#      どのリポジトリにもマージ済みの PR が見つからず、gh が失敗したリポジトリか、GitHub のリポジトリと読めない
#      push 先の URL がある）ときも止める
#   0. （1 の前）ローカルの <branch> の先端が既定ブランチ（なければ、追うリモートの既定ブランチを fetch した
#      もの）の祖先でなければ、何も消さずに ERROR で止まる（マージが途中で止まったのに続けて呼ぶと、1 で worktree
#      が、無視されたファイルごと消える。4 の -d で未マージに気づいても遅い）。ローカルのブランチが無ければ見ない。
#      既定ブランチの上流を読めない（for-each-ref が失敗）ときも、何も消さずに ERROR で止まる
#      第 2 引数を受けたら、その後の既定ブランチの第 1 親の列に、<branch> の先端を 2 番目以降の親に持つマージ
#      コミットが無いときも、何も消さずに ERROR で止まる（/git-merge の --no-ff のマージが別の worktree や別の
#      ブランチで行われ、このブランチのマージコミットが無い）
#   1. <branch> をチェックアウトしている worktree があれば削除（変更が残っていれば失敗する）
#      どの worktree から実行しても、既定ブランチの worktree に移ってから行う。メインの worktree でチェックアウトして
#      いれば削除せず、2 で既定ブランチへ切り替える（未コミットの変更があるか、git status が失敗するか、既定ブランチが
#      別の worktree にあれば、何も変えずに ERROR で止まる。当たったものをまとめて示す）
#      既定ブランチがどの worktree にも無く、メインの worktree が <branch> でないブランチ（ほかのセッションの作業）か
#      detached HEAD を取り出していれば、どの worktree も切り替えず、2 は refs/heads/<既定ブランチ> を fetch . で
#      fast-forward する（分岐しているか、ほかの worktree が取り出していれば ERROR で止まる）。4 は既定ブランチに入っていることを確かめ直して -D で消す
#   2. 既定ブランチ（main / master）へ切り替え、fetch --prune、追跡ブランチへ merge --ff-only（既定ブランチの上流がリモートの追跡ブランチでなければ省く）
#      （ローカルとリモートの履歴が分岐していれば ff できずに失敗し、気づける）
#      merge で配置するものが変われば NOTE で通知する（上流が無くても、第 2 引数があれば見る。判定の目印のファイルは、差の起点と HEAD のどちらかにあればよい）。ハーネス（同期のコマンドの claude-setup か claude-sync.sh を持つ）では、crates、nix、claude-settings.json か flake なら取り込む側の
#      lock の更新と rebuild、配布元（claude、config、共通の辞書の crates/ja-terms/prh.yml。claude-sync.sh を持つ古いバージョンは .claude）なら claude-sync。rebuild する構成のリポジトリ（nix-rebuild.sh を持つ）では、
#      modules、hosts、secrets、flake なら rebuild。両方を持つリポジトリ（自分の配布元を配布し、自分で rebuild する）では、
#      rebuild と claude-sync
#   3. origin から予約のタグ（adr-NNNN、issue-NNNN。ほかの clone が push したものを含む）を取ってきて、あれば、
#      既定ブランチの履歴に記録が入った番号のタグを、ローカルとリモートから消す（design-records prune）。
#      design-records が無いか origin に届かなければ残して続け、prune が失敗したら ERROR で止まる。
#      既定ブランチが origin を追うときは、origin に届かなければ 2 の fetch で止まる（既定ブランチを最新にできず、
#      5 のリモートブランチの削除もできないので、続けない）。3 で残して続けるのは、既定ブランチがほかのリモート
#      （fork の upstream）を追うとき
#   4. ローカルブランチを削除（-d。0 で確かめたあとの安全網。メインの worktree を切り替えなかったときは、既定ブランチに
#      入っていることを確かめ直して -D。-d は上流の無いブランチを、既定ブランチでない HEAD と比べて拒む）
#   5. リモートブランチを削除。ただし、ls-remote の今の先端で比べて、リモートの既定ブランチがブランチの先端を含まないとき（push 前）、
#      リモートのブランチに手元の既定ブランチに無いコミットがあるとき、リモートの既定ブランチが手元に無いとき、リモートを読めないときと、
#      push 先（リモートの pushurl があればその全部、無ければ url の全部。insteadOf の書き換えの前と後の両方）の
#      GitHub のリポジトリに、ブランチを head とする open PR か、base とする open PR（積み重ねた上の PR）があるとき
#      （削除で PR が閉じる）と、それらを確かめられないときは、削除せず残す。head とする PR は、gh の既定の
#      リポジトリ（fork からの upstream PR 等）でも探す。push 先に GitHub のリポジトリが無ければ、base とする PR は探さない。
#      base とする PR があれば
#      （push 前でも）、PR ごとに base を既定ブランチへ付け替えるコマンド（pre-merge-check の検査 10 と同じ形）と、
#      付け替えの後にリモートブランチを消すコマンドを示す（push 前なら、既定ブランチの push を先にする）。
#      先端は url から読むので、push 先ごとの先端を push の前に読み、どれかが比べた先端と違うとき（url と食い違う
#      pushurl）か、読めない push 先があるときは、どの push 先からも削除せず残す。削除は比べた先端を --force-with-lease の条件にする（判定の後の
#      push を消さない。拒まれたら残し、もう消えた push 先を示す）。
#      pushurl が複数で、一部の push 先にブランチが無く git push --delete が失敗しても、どの push 先にもブランチが
#      無いことを確かめれば、NOTE を出して削除できたとする
#
# 出力:
#   NOTE: <branch> は手元にもリモートにも無く、マージ済みの PR <url> を痕跡として...（マージ済みの PR だけが痕跡のとき）
#   WORKTREE_REMOVED: <path>|none
#   NOTE: <default> にリモートの上流が無いので、<default> の更新を省いた（...）（上流が無く、origin があるとき）
#   NOTE: rebuild が要る（...）。... / NOTE: lock の更新と rebuild が要る（...）。... / NOTE: claude-sync が要る（...）。...
#     （該当するときだけ。0 行以上）
#   RESERVATIONS_RELEASED: <tag>...|none|skipped (...)|kept (...)
#   LOCAL_BRANCH: deleted|none
#   NOTE: git push <remote> --delete <branch> は失敗したが（...）、どの push 先にも <branch> が無いことを確かめた
#     （一部の push 先にブランチが無かったときだけ）
#   REMOTE_BRANCH: deleted|kept (...)|none
#     gh pr edit <番号> --base <既定ブランチ> -R <owner/name>（base とする open PR で残したときだけ。PR ごとに 1 行）
#     git push <remote> --delete <branch>（同じく、その後に 1 行。どちらも行頭に空白 2 つ）

. "$(dirname "$0")/lib/claude-hooks-script.sh"
claude_hooks_script post-merge-cleanup "$@"
