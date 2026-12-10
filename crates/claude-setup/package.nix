# claude-setup: ハーネスを Claude Code の設定に配布する設置のコマンド（ADR-0084）。claude-code.nix から callPackage され、
# claude-sync と home-manager の activation が呼ぶ。flake.nix の packages 出力（nix build .#claude-setup）と checks も
# ここを参照する
{
  lib,
  rustPlatform,
  git,
  makeWrapper,
  callPackage,
}:
let
  gitCheckConfig = callPackage ../../nix/lib/git-check-config.nix { };
in
rustPlatform.buildRustPackage {
  pname = "claude-setup";
  version = "0.1.0";
  src = ./.;
  cargoLock.lockFile = ./Cargo.lock;
  # tests/sync.rs は一時の clone（bare の origin を含む）で git を実行する
  nativeCheckInputs = [ git ];
  # sync は記録した環境の層の clone から git で書き出す（ADR-0111）。home-manager の activation の PATH に git が
  # あるとは限らないので、git を PATH の後ろに追加して包む（後ろにするのは、ユーザーの git と、その git だけが見つける
  # 資格情報の helper を先に使うため）
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    wrapProgram $out/bin/claude-setup --suffix PATH : ${lib.makeBinPath [ git ]}
  '';
  # sandbox に無い git の全体設定を環境の側から渡す（lib/git-check-config.nix）
  inherit (gitCheckConfig) preCheck;
  meta.mainProgram = "claude-setup";
}
