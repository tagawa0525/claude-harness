---
type: ADR
status: proposed
date: 2026-12-11
requires: [ADR-0084, ADR-0087]
supersedes: []
superseded-by:
issues: ["#477"]
---

# ADR-0114: NixOS でない Linux には、Windows と同じスクリプトで cargo install と claude-setup により入れる

## 背景

会社の機械（Linux と Windows。Linux は NixOS の機械と NixOS でない機械の両方。2026-12-11 のユーザーの回答）にハーネスを
入れる。会社では Nix より claude-setup が主流になる見込み（#353）。今の入れ方は 2 つ（2026-12-11、`bb302a0e`）。

- NixOS か home-manager の機械: `homeManagerModules.default`（`nix/claude-code.nix`）。バイナリは store から
  `~/.claude/bin` への link（`home.file`）で置き、activation が `claude-setup sync` と `claude-setup settings` を呼ぶ
- ネイティブの Windows: `scripts/install-windows.sh`（ADR-0084）。clone の crate を `cargo install --root ~/.claude` で
  入れ、`claude-setup sync`、`settings`、`git-attributes`、`git-hooks` を呼び、`~/.bashrc` の PATH と `~/.claude` の
  自動メモリの退避のリポジトリを作る

`install-windows.sh` のうち Windows に固有なのは、exe の名前の `.exe`、hook のパスを `cygpath -w` で Windows の形に
すること、動いている exe を退けてから入れること（Windows は動いている exe の上書きを拒む。#414）の 3 つで、ほかの手順は
OS によらない。Linux では動いているバイナリのファイルを rename で退けても、動いているプロセスはそのまま動く。

hook が呼ぶ ja-terms、commit-refs、gitleaks の見つけ方（`crates/claude-hooks/src/tools.rs` の `find`）も Windows に寄って
いる。環境変数（Nix のラッパーが store のパスを固定する）が無いと、Windows は名前で起動し（Windows の起動は PATH の前に
claude-hooks のディレクトリを探す）、Linux は None を返して、git hook はどのコミットも止める（cargo で直接ビルドしたものが
PATH の別のバージョンで判定しないため。ADR-0085、ADR-0086）。

## 決定の要因

- NixOS でない Linux でも、Windows と同じ `~/.claude` の内容と hook の登録になること
- 入れる手順を OS ごとに書き分けないこと（片方だけが直って古くなる）
- home-manager が管理する機械の `~/.claude/bin` の link と settings.json を、スクリプトが壊さないこと

## 検討した案

- 案 1: `install-windows.sh` を、OS を見て `.exe` と `cygpath` を切り替える 1 つのスクリプト `scripts/install.sh` にする
- 案 2: Linux 用の `scripts/install-linux.sh` を別に書く
- 案 3: NixOS でない Linux にも Nix を入れ、home-manager の module で入れる
- 案 4: 入れる手順を `claude-setup install` のサブコマンドとして Rust に移す

## 決定と理由

採用: 案 1。

- `scripts/install-windows.sh` を `scripts/install.sh` に改名し、Git Bash（`uname -s` が `MINGW*` か `MSYS*`）では exe の
  名前に `.exe` を付け、hook のパスを `cygpath -w` で渡す。ほかでは付けずに `$HOME` を展開した絶対パスを渡す。退けてから入れる
  手順は OS によらず同じに行う（Linux でも害は無く、分けると片方だけが試される）
- hook が呼ぶコマンドは、環境変数が無ければ claude-hooks の隣のファイルを使う（OS によらない）。隣にも無ければ、Windows は
  名前で起動し、Linux は今のとおり None を返す。スクリプトは Linux で、PATH の gitleaks への link を `~/.claude/bin` に置く
  （git hook を起動する git の PATH に頼らない）
- home-manager の管理する機械（`/etc/NIXOS` がある、または `~/.claude/bin/claude-hooks` が `/nix/store` の下への link）では、
  何も変えずに止まり、home-manager の module を案内する。スクリプトの入れたバイナリは activation の link と衝突し、
  `claude-setup settings` の登録は次の activation が上書きする
- 文書は `docs/windows.md` を `docs/install-with-cargo.md` に改名し、前もって入れるものを OS ごとの節に分け、スクリプトの
  説明は 1 か所に置く

案 2 を採らないのは、手順の大半が同じで、片方だけが直って古くなるため（決定の要因の 2 つ目）。案 3 を採らないのは、会社の
機械では Nix が主流でない見込みで、入れられない機械がありうるため。案 4 を採らないのは、今のスクリプトが Windows の CI で
確かめられていて、Rust に移す利点（シェルの違いの吸収）が、OS の切り替えの 2 か所に対して小さいため。

### 帰結

- NixOS でない Linux の前もって入れるもの（Rust の toolchain と C のリンカ、gh、gitleaks、git）は、ユーザーが入れる。
  sudo の無い機械でも、rustup と、gh と gitleaks のリリースのバイナリはユーザーの権限で入る
- Windows の機械の更新の手順（`bash scripts/install-windows.sh`）は `bash scripts/install.sh` に変わる
- SGE などの計算機の待ち行列の文とスクリプトは、環境の層（ADR-0111）に置く

### 確認

- Linux の CI（`linux.yml` の `setup`）で `scripts/install.sh` を流し、登録した PreToolUse hook が main への `git commit` を
  止めること、`~/.claude/bin` のコマンドが `~/.bashrc` の PATH で見つかることを確かめる
- 同じジョブで、`~/.claude/bin/claude-hooks` が `/nix/store` の下への link の HOME では、スクリプトが何も変えずに止まることを
  確かめる
- Windows の CI（`windows.yml` の `setup`）は、改名したスクリプトで今の確認を続ける
