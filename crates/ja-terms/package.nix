# ja-terms: 崩れた日本語の語の辞書（prh.yml）を読み、prh 5.4.4（textlint-rule-prh 6.0.0 が使うバージョン）と同じ意味で文に当てる Rust の crate と
# CLI（ADR-0085）。git-hooks.nix（pre-commit）、claude-hooks のラッパー（commit-msg の git hook と PreToolUse のルール）、claude-code.nix（~/.claude/bin）、
# history-rewrite のテストが callPackage する。flake.nix の packages 出力（nix build .#ja-terms）と checks もここを参照し、
# ビルドの中でテストを流す
{
  lib,
  rustPlatform,
  makeBinaryWrapper,
  git,
}:
rustPlatform.buildRustPackage {
  pname = "ja-terms";
  version = "0.1.0";
  # prh.yml（共通の辞書）はテストが読む。CLI は埋めず、claude-setup sync が ~/.config/ja-terms/prh.yml に配布したものを読む（ADR-0097）
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
      ./prh.yml
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  # ja-terms staged のテストは、一時の git のリポジトリにステージして確かめる
  nativeCheckInputs = [ git ];
  # ja-terms staged は git を呼ぶ。pre-commit が呼ぶ ja-terms は、ユーザーの PATH（git の無い PATH や古い git）に左右されない
  # よう store の git を先に置く（cargo install する Windows では PATH の git を使う）
  nativeBuildInputs = [ makeBinaryWrapper ];
  postInstall = ''
    wrapProgram $out/bin/ja-terms --prefix PATH : ${lib.makeBinPath [ git ]}
  '';
}
