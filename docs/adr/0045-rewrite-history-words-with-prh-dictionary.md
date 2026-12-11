---
type: ADR
status: accepted
date: 2026-10-21
requires: [ADR-0013, ADR-0014]
supersedes: []
superseded-by:
issues: []
---

# ADR-0045: 履歴の中の崩れた語を、prh の辞書で filter-repo に 1 回流して直し、番号は commit-refs rewrite-history で付け直す

## 背景

ADR-0014 の辞書（`modules/home/parts/ja-terms/prh.yml`）は、これから書く文書とコミットの本文の崩れた語を止める。
過去の文書、コードのコメント、コミットの本文には、辞書を足す前の語が残る。xlc では 2026-10-11 に履歴の語を直し、
記録の中のコミットの番号を付け直した。そのツールは xlc の `references/history-rewrite/`（git で追跡していない）にしか
なく、次の問題があった。

- 規則を `cb_lib.py` の `RULES` に手で書き直していて、辞書と食い違っていた（`RULES` の「効き」は辞書に無く、辞書が
  「エッジケース」に直す規則は `RULES` に無い）
- 対象のリポジトリとツールの置き場のパスが決め打ち
- 番号の付け直しは、filter-repo を前の回の commit-map で繰り返して収束させる（ADR-0013 が採らなかった案 A）。
  付け直しの規則も、`commit-refs`（ADR-0012）とは別に Python で書いていた
- 書き換えたものを生きているリポジトリに移す手順は、スクリプトに残っていない

ユーザーは、references にしか無いツールはきちんと昇格させておくよう指示した（ユーザー 2026-10-21）。

## 決定の要因

- 規則の出典を 1 つにする。書き換えた履歴が、hook（ADR-0014）の検査を通る形になる
- 番号の付け直しは ADR-0013 の `commit-refs rewrite-history` に任せ、規則を 2 か所に書かない
- 書き換えた後の履歴が、元の履歴に語の変換だけを当てたものであることを、ref を移す前に確かめる
- 元のリポジトリは、書き換えて確かめ終わるまで変えない

## 検討した案

- 置き場
  - 案 A1: nixfiles の `modules/home/parts/history-rewrite/` に Python の CLI として置き、`package.nix` でビルドして
    PATH に入れる（`commit-refs` と同じ形）。手順はスキル `.claude/skills/history-rewrite/` に書く
  - 案 A2: xlc の `scripts/` に置く
- 規則の出典
  - 案 B1: prh.yml を読み、prh 6.0.0 と同じ意味で当てる。辞書に無い 1 回限りの置き換えは、同じ形のファイルを引数で
    足す
  - 案 B2: 規則をツールに書く（`cb_lib.py` の形）
  - 案 B3: textlint の `--fix` を各ブロブに当てる
- 番号の付け直し
  - 案 C1: 2 つのステージにする。ステージ 1 は filter-repo の file-info-callback と message-callback で語だけを 1 回で直す。ステージ 2 は
    同じリポジトリで `commit-refs rewrite-history .git/filter-repo/commit-map`（ADR-0013）
  - 案 C2: 語と番号を同じ callback で直し、filter-repo を収束まで繰り返す（xlc のツール）
  - 案 C3: `commit-refs rewrite-history` に辞書の適用を足す（Rust）
- 直す範囲
  - 案 D1: テキストのブロブ（先頭 8000 バイトに NUL が無く、UTF-8 として読めるもの）の全文と、コミットとタグの本文
  - 案 D2: textlint-rule-prh と同じく、Markdown の Str ノードだけ

## 決定と理由

採用: 案 A1、B1、C1、D1。

置き場（A1）: 辞書は nixfiles のもので、ツールはどのリポジトリでも使う（A2 は xlc に固有でないものを xlc に置く）。
ツールは Rust の crate にし、辞書は ja-terms のライブラリ（`Dictionary::apply`）、表の揃え直しは fix-markdown-lint の
ライブラリで当てる。ステージ 1 は `git fast-export` と `git fast-import` を直に扱う（ADR-0088）。

辞書（B1）: B2 は辞書と食い違う。B3 はブロブごとに node を起こし、Markdown のコードを直さない（下の D1）。

- 既定の辞書は ja-terms の prh.yml に、対象のリポジトリの `.ja-terms/prh.yml` があれば重ねたもの（hook と同じ組。ADR-0096）。
  `--dictionary` で置き換え、`--extra-rules` で規則を足す（どちらも prh の形で、重ねて渡せる。規則は渡した順に並べ、prh の
  `Engine.merge` のように同じ expected の規則を外さない）
- 一致の意味は prh 6.0.0（`lib/engine.js`、`rule.js`、`paragraph.js`、`changeset/`）に揃える:
  - 文章を `\n{2,}` で段落に分け、段落ごとに、すべての規則の一致を元の文字列の上で集める（規則を順に当てない）
  - 重なった一致は、同じ開始なら長い方、違う開始なら先の方を採る
  - expected の `$1`〜`$99` は捕捉した群に置き換える
  - 一致した文字列が expected と同じなら直さない
- pattern は prh と同じく、`/…/` を JavaScript の正規表現（u フラグと m フラグ）、ほかを固定の文字列として読む。
  正規表現は ECMAScript の正規表現のエンジン（regress）で、書き直さずに読む（ADR-0085）
- 辞書を読むとき、どの規則も specs を確かめる（prh と同じ）。書き直しの誤りは、ここで止まる

2 つのステージ（C1）: C2 は ADR-0013 が案 A として採らなかった方式で、付け直しの規則も 2 か所になる。C3 は lookbehind を読む
ために fancy-regex のような crate が要り、JavaScript の正規表現の意味の書き直しを Rust で書くことになる。

- ステージ 1 は番号に触らない（`--preserve-commit-hashes`）。番号はステージ 2 の `commit-refs` だけが付け直すので、規則は
  `commit_refs::Map`（ADR-0012）の 1 か所に残る。番号の置き換えは同じ桁数なので、ステージ 1 で揃えた表は崩れない
- ステージ 1 は空になったコミットも消さない（`--prune-empty=never`、`--prune-degenerate=never`）。語を手で直しただけの
  コミットは、変換の後に親と同じ中身になる。消すと元のコミットとの 1 対 1 の照合ができず、文書がそのコミットを指して
  いると、ステージ 2 が「消えたコミットを指す」で止まる
- ステージ 1 の後に、元のすべてのコミットについて、書き換えた後のものと突き合わせる（照合）。作者とコミッターと符号化、
  親の対応、本文（元の本文に変換を当てたもの）、すべてのファイル（テキストは変換を当てたもの、ほかは元のまま。
  symlinkとサブモジュールは元のまま）、ブランチとタグの行き先（注釈つきのタグは、元のタグに変換を当てた
  オブジェクト）が合わなければ止める。番号の変わらないコミットも確かめる（変換が中身を変えるはずなのに
  filter-repo が当てなかったものを見る）。元のオブジェクトはミラーから alternates で読み、書き換えたリポジトリに
  ref を足さない
- 照合の期待は、filter-repo 2.47.0 が fast-export に渡す設定と同じ形にする: タグの本文の署名を外す
  （`--signed-tags=strip`）、tagger の無いタグに仮の tagger を付ける（`--fake-missing-tagger`）。本文は元の符号化の
  まま渡す（`--preserve-commit-encoding`。UTF-8 に直すと encoding の見出しが消える）。ステージ 2 がすぐに全体を
  書き直すので、ステージ 1 では repack しない（`--no-gc`）
- ステージ 2 の照合と ref の移し方は ADR-0013 のとおり。`commit-refs` が止まれば、ツールも止まる

直す範囲（D1）: 直したいのは、コードのコメントとコミットの本文の語でもある。ja-terms の pre-commit も、コードと
テキストはファイルの全体を見る（`@textlint/text`）。D1 は Markdown のコードブロックとインラインのコードも直すので、
語そのものを例に挙げる文書（辞書と、辞書のテスト）は、除くパス（`--exclude`、既定は無し）で外す。語を論じる文書でも、
その語が直す対象の造語なら外さずに直す（xlc の ADR が論じる、確率テーブルを指す造語。ユーザーの判断、2026-10-21）。Markdown と
本文の表は、直した行を含む表だけを fix-markdown-lint.py の `format_table` で揃え直す（run-checks の Markdown の
自動修正と同じ形にし、書き換えで崩れた表を残さない）。

textlint との違い: textlint-rule-prh は、Markdown の Str ノード（インラインのコードと見出しの外の文）ごとに prh を呼ぶ。
このツールは全文を段落に分けて呼ぶので、次が違う。

- prh の `prh:disable` の指示は当てない。prh は指示のある段落の一致を外すが、その段落は textlint ではノードで、全文では
  空行の間になり、同じ範囲にならない。全文の段落で当てた版は、インラインのコードに指示の名前を書いたこの ADR の
  段落を丸ごと外し、textlint が見つける語を残した（2026-10-21、PR #413 の辞書で、この ADR と `prh_rules.py` の
  4 か所）。xlc と nixfiles の履歴に、指示を使った文書は無い（2026-10-21 に `git log --all -S'prh:disable'` で確かめた）。
  残したい語は、除くパスで外す
- lookbehind と `^` が見る前の文字が、ノードの切れ目（インラインのコードの直後など）で違う。textlint ではノードの
  先頭で `^` が当たり、このツールでは当たらない。この差で残った語は、書き換えた後の hook が見つける（xlc と
  nixfiles の履歴で起きるかは確かめていない）

書き換える場所: ツールは `--source` のリポジトリに書き込まない。`--workdir` にミラー（`original.git`、書き換える前の
控え）と、ミラーのブランチとタグを持つ作業ツリーつきのリポジトリ（`rewritten`）を作り、そこで 2 つのステージを実行する。
`commit-refs rewrite-history` が、作業ツリーを持ち、ほかの worktree の無いリポジトリを前提にするため（ADR-0013 の
「始める前に止める」）。元の番号から最後の番号への対応表を `--workdir` の `commit-map` に書く。

生きているリポジトリへの反映のうち、ref を移すまでをスキルに書く。`rewritten` から fetch でオブジェクトを取り、
`git update-ref --stdin` の 1 つのトランザクションで、各ブランチとタグを「元の番号のままなら」の条件つきで移す。
ref を移す前の各 worktree の HEAD を控えれば、worktree の合わせ方は 1 つに決まるので、ツールの `sync-worktrees` が
行う。未コミットの変更は、ref を移す前の HEAD と比べて見つける（移した後は、書き換えたファイルがステージした変更に
見える）。変更の無い worktree は新しい HEAD に reset --hard し、変更のある worktree は変更を残したまま、書き換えた
ファイルに同じ変換を当てて番号を付け直す。機械で合わせられない worktree（対応表に無いコミット、部分のステージ、
衝突やマージなどの操作の途中、assume-unchanged か skip-worktree の印、持たれた index.lock、変換か番号の付け直しが
止まるファイル）は、何も変えずに出力に挙げ、人が合わせる。そのために、書く前にすべてを確かめ、止まるときは何も
書かない `commit-refs remap` を最初の書き込みにする。書き始めた後に止まった worktree は、パスを添えて出力に挙げる。
古いオブジェクトの掃除（`reflog expire` と `gc`）は
取り消せないので、issue にしてユーザーが決める。

履歴からパスを消す処理（2026-10-11 の xlc の `examples/*openmc-*.msgpack`）は入れない。その回だけのもので、
必要なら filter-repo を先に別に実行し、その commit-map で `commit-refs rewrite-history` を実行すれば済む（ADR-0013）。

### 帰結

- 良い点: 規則の出典が prh.yml の 1 つになり、書き換えた履歴は hook の辞書の検査を通る
- 良い点: 番号の付け直しは 1 回で終わり、規則は commit-refs の 1 か所にある
- 良い点: 照合が通らなければ止まり、元のリポジトリは変わらない
- 悪い点: prh の意味（段落、重なり、`$N`）を自前で持つので、prh の新しい版の変更には自分で追いつく（ADR-0085）
- 悪い点: textlint は Markdown のコードを見ないが、このツールは直す。語を例に挙げる文書は、除くパスで外す
- 悪い点: UTF-8 として読めないテキストのブロブは直さない（数を `NOT_UTF8:` に出す）。宣言した符号化（`encoding` の
  見出し）が UTF-8 でない本文は変えず、直す語があれば止める（UTF-8 の語を書くと文字化けする）。UTF-8 として読めない
  本文があると止まる
- 悪い点: 部分のステージのある worktree、操作の途中の worktree、assume-unchanged か skip-worktree の印のある
  worktree（sparse checkout を含む）は、`sync-worktrees` が合わせずに残すので、人が合わせる
- 悪い点: fast-export が書き出さない見出し（jj の `change-id` など）のあるコミットは、照合が合わずに止まる（見出しの
  名前を示す）。そうしたリポジトリは、このツールで書き換えない

### 確認

- 2026-11-14 に Rust に移した後は、辞書の読み方と当て方を ja-terms の `tests/prh.rs` が、書き換えを
  `modules/home/parts/history-rewrite/tests/`（`run.rs`、`sync.rs`、`transform.rs`）が確かめる。下の 2 項は Python の版の
  テストの記録で、移す前にその CLI を呼ぶテストを Rust の版に向けて流して通った（ADR-0088 の確認）
- `modules/home/parts/history-rewrite/test_prh_rules.py`: ja-terms の辞書と specs を読む、長さの違う lookbehind と `^`、
  `\r` の後の `^`、`.` が行の終わりに当たらない、lookahead の `\n?`、固定の文字列、patterns、`$N`、expected と同じ
  一致を直さない、元の文字列の上で集める、重なりの扱い、`prh:disable` を文として読む、前の段落を lookbehind が
  見ない、扱わない書き方で止まる
- `modules/home/parts/history-rewrite/test_history_rewrite.py`: 一時的なリポジトリ（2 本のブランチ、注釈つきと軽量の
  タグ、番号を書いた文書と本文、表、コードのコメント、バイナリ、symlink、除くパス、語を手で直しただけの
  コミット、署名つきのタグと tagger の無いタグ、encoding の見出しのあるコミット、UTF-8 でないテキスト、コードフェンスの
  中の表、CRLF の表）を書き換え、語が直る、表が揃う、番号が最後の番号になる、すべての元のコミットが対応する、元のリポジトリが
  変わらない、同じ辞書の textlint が書き換える前は語を見つけ書き換えた後は見つけない、変換と違う履歴を照合が止める。transform は
  無いファイルで止まり、symlink を変えない。sync-worktrees は、ref を移した後の一時的なリポジトリ（メイン、detached HEAD、
  変更のある worktree、部分のステージ、assume-unchanged の印の下の編集、`git rm --cached`、コンフリクトを解いてステージした
  マージの途中、`git add -N`（ファイルを消したものを含む）、操作の印の無いコンフリクトの項、読み出し専用にした編集、持たれた
  index.lock、remap が止まる番号、HEAD を移す git の失敗）で、変更の無い worktree が新しい履歴に合い、追跡していない
  ファイルが残り、変更のある worktree は変更とステージ（外したパスと add -N を含む）が残って語と番号が直り（読み出し
  専用のファイルは権限を残して）、部分のステージ、印の下の編集、マージの途中、コンフリクトの項、index.lock、remap が止まる
  worktree と対応表に無いコミットの worktree は変わらず、書き始めた後の失敗は worktree のパスを示して変更を残す
- テストは nixfiles の今の prh.yml（main の 8d6261ea、100 の規則）を読み、どの規則の specs も通る。PR #413 の時点の
  prh.yml（35 の規則）も、specs を通って読めることを手で確かめた（2026-10-21）
- nixfiles の clone（2026-10-21、main の 8d6261ea の 2634 コミット、同じ時点の辞書。辞書と辞書のテストを除くパスに
  渡した）で、語のステージと照合とステージ 2 が 17.6 秒で通った（1443 のブロブと 278 の本文を直した）。このブランチの
  `history-rewrite transform` を同じ辞書で ADR とスキルに当てた結果も、textlint（prh）の指摘が 0 になった

## 補足

xlc の `references/history-rewrite/`（`callback2.py`、`cb_lib.py`、`iterate3.sh`、`msgcallback.py`、`verify2.py`）が元に
なったツール。照合の方式（元の全コミットと 1 対 1 で、メタデータ、親、本文、すべてのファイル）は `verify2.py` を引き継いだ。

実装の途中で試して変えた版:

- **段落の区切りを prh の正規表現のまま当てる版**: prh の `/([^]*?)\n{2,}/g` を Python の re で
  `([\s\S]*?)\n{2,}` として当てると、区切りの無い長い末尾で開始の位置ごとに読み直し、長さの 2 乗の時間がかかった。
  nixfiles の履歴の 3656 のブロブで、語の変換だけで 271 秒（cProfile で `_paragraphs` が 270.6 秒）。区切りの
  `\n{2,}` だけを探して切る形にした（同じ段落になる）

## 変更

- 2026-11-11: worktree の合わせ方を、スキルの手順からツールの `sync-worktrees` に移した。前は「生きているリポジトリへの
  反映は、worktree ごとに判断が要る（未コミットの変更、チェックアウト中のブランチ）のでスキルに書く。」。スキルの
  手順は変更の無い worktree に変数のパスで `git reset --hard` を打ち、guard-git-reset-hard（ADR-0062）が止めるので、
  書いてあるとおりに実行できなかった（xlc のセッションの報告では、書き換えで理由つきの解除を使った。#667）。
  手順をツールに移すことは、ユーザーが認めた（ユーザー 2026-11-11）。比べた案: (a) スキルのまま
  解除を使う（実行のたびに hook を外し、hook が守る未コミットの変更の検査を人の目に戻す）、(b) hook を変える（変数の
  パスは書き方からディレクトリを決められず、止める側に倒す方針を崩す）、(c) `run` に入れる（`run` は ref を移す前に
  走り、元のリポジトリに書き込まない）。ツールの中の git は Bash の hook を通らないので、hook が見る「未コミットの
  変更が無いこと」を、ツールが ref を移す前の HEAD と比べて確かめる。部分のステージは、前の手順ではファイルの全体を
  ステージし直して失っていたが、何も変えずに人に返す。diff-files が見ない変更（assume-unchanged の印）と、HEAD を
  移すと古い履歴を持ち込む操作の途中も、同じく人に返す（#673）
- 2026-11-14: ツールを Python から Rust の crate に移した（ADR-0088。#101 の段階 7）。置き場（A1）の前は「ja-terms の辞書と
  fix-markdown-lint.py の両方を store のパスで参照できる（git.nix の textlint と同じ形）。ステージ 1 は filter-repo の Python の
  callback なので、ツールも Python で書く。依存（git-filter-repo、pyyaml、regex）は `python3.withPackages` で入れる。
  ADR-0012 の「依存を増やさない」は `commit-refs` の crate の話で、ここには当てない。」。辞書（B1）の pattern の読み方の前は
  「Python の `regex` に書き直すのは、prh の辞書が長さの違う選択肢を lookbehind に使い（PR #413 の
  `(?<=[にがのをはもでな、]|^)抜け`）、標準の re ではそれを読めないため」と、`^`、`$`、`.` を読み替え、当たる範囲が
  Python と違う書き方と書き直していない書き方で止める項。filter-repo は Python のプログラムなので、callback を Rust に
  しても Windows で Python が要る（ADR-0088 の決定の要因）。ステージ 1 は fast-export と fast-import を直に扱い、C1 の
  filter-repo の設定（`--preserve-commit-hashes`、`--prune-empty=never` など）に当たる振る舞いを同じにした。2 つのステージ（C1）の
  C3 を採らない理由のうち「lookbehind を読むために fancy-regex のような crate が要り」は、ja-terms が regress で読むように
  なって当たらなくなった。C3 を採らない今の理由は ADR-0088 の案 3（語の変換と番号の付け直しの間の照合ができない）
- 2026-11-19: 既定の辞書を、ja-terms の prh.yml に、対象のリポジトリの `.ja-terms/prh.yml`（`run` は `--source` の、`transform`
  は今のディレクトリの作業ツリー）があれば prh の `Engine.merge` で重ねたものにした。前は「既定の辞書は ja-terms の prh.yml
  （hook と同じもの）。`--dictionary` で置き換え」。hook がリポジトリの辞書を重ねるようになり（ADR-0096）、履歴の書き換えも
  同じ語を直すため。`run` は使ったリポジトリの辞書を記録（`DIR/words` の `repo-dictionary` の行）に残し、`--repo-dictionary`
  で明示もできる
