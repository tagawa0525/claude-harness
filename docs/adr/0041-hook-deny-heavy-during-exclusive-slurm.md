---
type: ADR
status: accepted
date: 2026-10-20
requires: [ADR-0007, ADR-0023, ADR-0026]
supersedes: []
superseded-by:
amended-by: [ADR-0042]
issues: ["#365", "#616", "#618", "#176", "#50", "#184"]
---

# ADR-0041: 排他の Slurm のジョブ中の全コアの手元の計算を hook で止める

## 背景

排他の Slurm のジョブ（時間を記録する測定。ADR-0007、ADR-0026）の間に手元で全コアを使うと、その時間が乱れて
再測定になる。2026-10-13 に手元の 16 スレッドの格子計算で 10 分の測定が再測定になり、2026-10-15 には委任した
担当が 5 回以上、排他のジョブ中に `cargo test`・`cargo build`（全コア）・格子の計算を手元で実行した。
規則は `.claude/skills/slurm-run/SKILL.md` と delegate スキルに書いてあったが、守られなかった。

ADR-0026 は案 B（時間を測るジョブの間は手元で全コアを使わない）と、その結果の「数分のビルドも手元でよい」を、「長い測定の間はビルドを含むチェックも PR も
止まる」ことと「数分のビルドの乱れは誤差として小さい」ことから採らなかった。今回の事故は、
再測定になった（10 分の測定）ほか、同じ違反が 1 日に 5 回以上繰り返された。

## 決定の要因

- 文章の規則は読み飛ばされる。squeue で機械的に判定できる禁止は hook に置く（`.claude/README.md` の使い分け）
- 測定の間も、1 コアに限れば手元の作業は続けられる。止めるのは全コアを使いうる形だけにする
- r995 以外のホストでは判定の材料が無い。誤って止めるより通す（hook は検査であって環境の診断ではない）。
  ただし squeue があるのに結果を使えないときは、黙って通さずユーザーに見せる（ADR-0033）
- 判定できない形（何を実行するか決められないコマンド）は、止める側に倒す（ADR-0025）
- マージの前のチェック（`run-checks.sh`）は、排他のジョブの間（数時間）に止めると、マージが数時間できない。
  hook で止めず、スクリプト自身が 1 コアに限って遅く実行する

## 検討した案

- 案 A: 規則を文章のまま強める。2026-10-15 に守られなかったため採らない
- 案 B: 排他のジョブ中は、手元の cargo と nix build をすべて止める。ADR-0026 の案 B と同じで、測定の間のチェックと PR が
  止まる。`taskset` で 1 コアに限れば乱れは小さいので、そこを通す形にする
- 案 C: エスケープ（`ALLOW_…=<理由>`）を設ける。今回の違反は「わかって外す」でなく規則を見落とした例だった。
  外す必要が出たら（ADR-0023）hook の不足として issue に書く
- 案 D（採用）: 排他のジョブが実行中のときだけ、対象のコマンドを、1 コアの `taskset` でない限り止める
- 案 E: 当初の案。`-j 1` も通す。レビューで、`-j` は cargo のコンパイルの並列度の一部しか限らない（rustc の
  codegen、proc-macro と build.rs、テストの実行、実行するプログラムは別にスレッドを使う）と指摘され、採らなかった
- 案 F: `run-checks.sh` を hook で止める。排他のジョブの間マージできなくなるため採らず、スクリプトが自己制限する

## 決定と理由

案 D を採る。`claude-hooks` の `guard-exclusive-slurm` が、次をすべて満たすときに deny する。

- コマンドが次のどれか。`env`・`sudo` などのラッパーと、`nix develop|shell [<flake>] -c <コマンド>` の中身はほどいて
  判定する（xlc の DVC のステージは `nix develop ../..#references -c` で包む）
  - `cargo build|check|test|clippy|run|bench`（alias の `b|c|t|r` も）
  - `dvc repro`
  - `nix build`、`nix flake check`
  - rebuild: `nix-rebuild rebuild|update`（`nix-rebuild.sh` を直に実行する形も）、modules/home/parts/shell.nix の
    関数 `rebuild`・`update`（パスで呼ぶ同じ名前のスクリプトは除く）、ビルドする
    サブコマンド（`switch`、`boot`、`test`、`build`、`dry-activate`、`build-vm`、`build-vm-with-bootloader`、
    `build-image`）の `nixos-rebuild`（`--rollback`、`--help`、`-h` を除く）、
    `home-manager switch|build`。`sudo` とフルパス（`/run/current-system/sw/bin/nixos-rebuild`）もほどいて判定する。
    ただし `hostname` が r995 でないと返すホストでは、手元でビルドする `nix-rebuild rebuild|update --local` を除く
    （ほかのホストのビルドは r995 に投げられる。`--local` は nixfiles の `nix-rebuild.sh` が手元でビルドする）。
    ssh の先は、接続先（`~/.ssh/config` の別名は `ssh -G` で HostName に解く）が r995 でないときだけ除く。shell の関数の
    `rebuild --local`・`update --local` は除かない（前の版の関数 `rebuild` は引数を捨て、
    それを定義したまま走っているシェルでは `--local` が落ちる）
  - `bin/` か、`release`・`debug` ディレクトリ（`target/`、`target/<triple>/`、`CARGO_TARGET_DIR` の下）にある
    `xs|lattice|core|chain`（`../../bin/xs` など相対も）
  - 何を実行するか決められないコマンド（`$CMD test`、`bash -s`、`source x.sh`）。サブコマンドを決められない
    `cargo`・`nix`・`dvc`（知らないオプションの後の語が、その値かサブコマンドか分からない）も同じ扱い
- 上のうち rebuild と nix のビルド（`nix build`、`nix flake check`、サブコマンドを決められない `nix`）でないものは、
  計算ノードの上で走るときだけ止める。計算ノードは、実行中の排他のジョブのどれかのノード（squeue の `%N`。計算
  ノードが複数あれば、ジョブの走るノードだけ）で、このホストの
  `hostname` か、ssh の接続先（`ssh -G` で HostName に解く。`localhost` と loopback はこのホスト）と、ドメインの前の名前を
  比べる。名前を固定しない。ホストか接続先が分からないとき（IP アドレス、縮めた形の `node[1-3]`）はノードとみなす。
  ほかのホストの手元のコアは、ノードの時間を乱さない
- nix のビルドは、nix-daemon の中で走りクライアントの `taskset` を引き継がないので、taskset で包んでも止める。
  計算ノードの上では常に、ほかのホストでは、そのビルドがノードに投げられるとき（`$NIX_CONF_DIR/machines`、既定
  `/etc/nix/machines` に、排他のジョブの走るノードがある。nixfiles の `nix.buildMachines`。ssh の先は読めないので投げるとみなす）に止める。
  `--builders ''` か `--builders @/dev/null` で手元でビルドするものは通す
- rebuild でなく、`taskset` が中のコマンドを 1 つの CPU に限っていない（`-c 3`、`-c 5-5`、マスク `0x4`。複数の CPU や読めない
  指定は 1 コアとみなさない）。コマンドを直に包む最も内側の `taskset` が効き、`bash -c '…'` の中のコマンドにも
  外側の指定が効く。`-j 1` と `CARGO_BUILD_JOBS=1` は限りとみなさない
- `squeue -h -t R -o '%h|%P|%j|%i|%N'` に、OverSubscribe（`%h`）が `NO` で、パーティション（`%P`）が `timed` の行がある。
  r995 の実機で、排他のジョブが `NO`、`-shared` などで共有できるジョブが `OK` か `YES` と出る。時間を記録するジョブは
  `slurm-run.sh --timed` で timed に投げる（ADR-0053）。既定の `main` の排他のジョブは、`--timed` のジョブに止められうる
  ので時間を記録に使わず、数えない

squeue は、対象のコマンドがあるときだけ呼ぶ。出力は別のスレッドで並行して読み（パイプを満たして終われないのを
避ける）、5 秒で打ち切る。`-O` の固定幅の列は長い名前がジョブ番号と続くので、区切りのある `-o` で読む。
squeue が無いホストと、排他のジョブが無いときは何もしない。squeue が失敗した、5 秒で終わらない、出力を読めない
ときは、通すが理由を systemMessage に出す。`cargo` と `nix` のサブコマンドは、値を取るグローバルオプションを
飛ばして読む。`nix develop|shell` の `-c` は、値を取るオプション（`--option k v`、`--expr` など）の値を飛ばして
最初のものを取る（`--help` があれば何も実行しない）。

拒否の文言にジョブの名前と番号を入れ、修正方法（`taskset` で 1 コアに限る、終わるまで待つ、`slurm-run.sh` で
投げる）を示す。rebuild を含むコマンドには、taskset が効かないことと終わるまで待つことを示し、r995 のほかでは
`--local` で手元でビルドする道も示す。エスケープは設けない。

`run-checks.sh` は、同じ判定（claude-hooks の `rules::exclusive_job`。`claude-hooks script run-checks` がこの関数を呼ぶ）で
排他のジョブを見つけたら、冒頭に知らせ、排他のジョブの計算ノードの上（`here`。hostname かノードが分からないときも）では 1 コアで実行する（`cargo` を
`taskset -c <最後の CPU>` と `-j 1` で、`nix flake check` を `--cores 1 -j 1` で）。ほかのホストでは `cargo` を限らず、
`nix flake check` を `--builders '' --max-jobs auto` で手元でビルドする。このスクリプトと `run-python-tests.sh` は
hook の対象にしない。

### 帰結

- ADR-0026 の「数分のビルドも手元でよい」を、排他のジョブ中に限って覆す。排他の測定の間、手元の全コアを使う
  `cargo` と格子計算は `taskset -c <1 コア>` に限られる（`nix build` と `nix flake check` は nix-daemon の中でビルドするので
  `taskset` で限れない。下の項と #618）。ビルドを含むチェックは遅くなるが止まらない。
  ADR-0026 自体は書き換えない（案 B を、1 コアに限る条件つきで取り入れる）
- 対象は決め打ちの一覧で、別の重い計算（直接の `openmc`、`cargo nextest`、`nix run`、`nix-build`）は止めない。
  足りないものは見つかったときに足す（rebuild は 2026-11-06 に足した。「## 変更」）
- `nix build` と `nix flake check` は、1 コアの `taskset` で包んでも止める（2026-11-14 から。前は通し、ビルドを
  1 コアに限らなかった。#618）
- 計算ノードの上では、何を実行するか決められないコマンドは `taskset` で包まない限り止まる。誤って止めるのは、
  排他のジョブの間だけである。ほかのホストでは止めないので、その中の nix のビルド（スクリプトの中の `nix build`、
  `nix develop` の devShell のビルド、`nix run`）は、ノードに投げられても止まらない
- 排他でないジョブ（`-shared`、OverSubscribe が `OK`・`YES`）と、`main` の排他のジョブは対象外（2026-11-15 から。「## 変更」）。#365 の run-checks.sh の直列化とは別の問題である

### 確認

- `.claude/tests/hooks.sh` が、偽の `squeue` で deny・許可・対象外・排他のジョブ無し、rebuild を 1 コアの `taskset` で
  包んでも止めることと、`nix develop -c sbatch` が
  guard-sbatch で止まることを確かめる。`modules/home/parts/claude-hooks/tests/git_spawn.rs` が、squeue の失敗の
  通知、squeue が無いときの沈黙、UTF-8 でない名前を確かめる
- `.claude/tests/scripts/language-checks.sh` が、`run-checks.sh` の自己制限を確かめる

## 補足

- 2026-10-21: 決定の要因の「判定できない形は、止める側に倒す（ADR-0025）」は、ADR-0042 で今後は広げないと決めた
  （hook は普通に書く形で判定し、作為的な抜け道は塞がない）。入っているコードは残す

## 変更

- 2026-11-06: 対象に rebuild（`nix-rebuild rebuild|update`、shell の関数 `rebuild`・`update`、ビルドする
  `nixos-rebuild`、`home-manager switch|build`）を足し、1 コアの `taskset` で包んでも止める。前は対象の一覧の nix は
  「`nix build`、`nix flake check`」だけで、taskset の条件は「`taskset` が中のコマンドを 1 つの CPU に限っていない」と
  どの対象にも掛かり、拒否の文言はどの対象にも「修正方法（`taskset` で 1 コアに限る、終わるまで待つ、`slurm-run.sh` で
  投げる）を示す」だった。
  rebuild は全コアでビルドするのに止めていなかった（#616 の 1）。r995 で `taskset -c 3 nix build --impure --expr …` の
  ビルダーの `/proc/self/status` の `Cpus_allowed_list` が `0-31`（クライアントは `3`）で、一般ユーザーが実行するビルドは
  nix-daemon の中で走り、クライアントの taskset を引き継がないと確かめたので、rebuild に taskset の例外を当てない。
  `sudo nixos-rebuild`（root は daemon を通さずにビルドしうる）で taskset が効くかは確かめていないが、`nix-rebuild update` と
  `home-manager` は一般ユーザーの権限で daemon を通すので、形で分けず rebuild はすべて待たせる
- 2026-11-14: r995 のほかのホストでは、手元でビルドする rebuild（`nix-rebuild rebuild|update --local`。ssh の先は
  接続先が r995 でないときだけ。shell の関数は除かない）を対象から外し、rebuild の拒否の文言に `--local` を示す。
  前は rebuild を「taskset で包んでも止める」だけで、ホストでは分けず、関数は「引数を捨てるので引数によらない」、
  文言は「taskset が効かないことと終わるまで待つことだけを示す」だった（nixfiles の関数の `rebuild` も引数を渡すように
  した）。ラップトップのビルドは r995 に投げられる（nixfiles の `nix.distributedBuilds`、`max-jobs = 0`）ので止める
  理由があるが、手元でビルドすれば r995 の時間を乱さない。r995 の上では `--local` でも r995 でビルドするので止め、
  `hostname` が失敗したときも止める側に倒す。既定のビルドは r995 に投げたまま（速い。ユーザーの判断）
- 2026-11-14: rebuild でない対象を、計算ノードの上で走るときだけ止め、ほかのホストではノードに投げられる nix の
  ビルドだけを（taskset で包んでも）止める（#176）。前は「r995 以外のホストでは判定の材料が無い。誤って止めるより通す」とし、
  ホストでは分けなかった。ラップトップも Slurm に投げるので squeue を持ち（nixfiles の `modules/slurm/submit.nix`）、
  r995 の待ち行列を見るので、手元のコアだけを使う cargo などまで止め、逆にラップトップの `taskset -c 3 nix build` は
  r995 でビルドするのに通していた。計算ノードは名前を固定せず、排他のジョブのノード（squeue の `%N`）と比べる。
  nix のビルドは、計算ノードの上でも taskset で包んで通していた（「`taskset` が中のコマンドを 1 つの CPU に限って
  いない」をどの対象にも掛けていた。#618）ので、taskset によらず止める。`run-checks.sh` も、前は「1 コアで実行する」をホストによらず当て、ラップトップの
  `nix flake check --cores 1 -j 1` のビルドは r995 に投げられていたので、r995 のほかでは手元でビルドする
- 2026-11-15: 数える排他のジョブを、パーティションが `timed` のものに絞る（#50）。前は「`squeue -h -t R -o '%h|%j|%i'` に
  OverSubscribe（`%h`）が `NO` の行がある」で、パーティションを見ず、`main` の排他のジョブも数えた。`run-checks.sh` の判定
  （`.claude/scripts/lib/slurm-exclusive.sh`）は、`claude-hooks script run-checks` が hook と同じ関数を呼ぶようになり（#101）、
  このファイルを source するものが無くなったので消した（#184）。
  守るのは時間の記録で、`main` のジョブは `--timed` のジョブに止められうる（SUSPEND。ADR-0053）ので時間を記録に使わず、
  守る対象が無い。xlc の 2026-10-30 に、`main` の排他のジョブ（Slurm 612、616。どちらも時間を記録しない）だけが走る間、
  マージの前のチェック（約 9 分）とマージの hook のチェック（約 11 分）が 1 コアに絞られた。squeue に `%P` を足し、hook と
  run-checks は同じ関数で判定する。絞らない案（`main` の排他のジョブも守る）は、止められる側（`main` のジョブ）が
  手元の全コアの計算で遅くなっても記録を壊さないので、守る理由が見つからず採らなかった。`slurm-exclusive.sh` に同じ絞り込みを
  足して残す案は、判定が 2 か所に分かれて食い違うので採らなかった
