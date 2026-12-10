//! `claude-setup sync [<ソースのリポジトリ>] [--site <環境の層> | --try-site <ディレクトリ> | --no-site]`: ハーネスの claude（CLAUDE.md、commands、
//! skills、scripts）を ~/.claude に同期する（ADR-0084）。nixos-rebuild を待たずに作業中のスキルの変更を反映するためのコマンドで、home-manager の
//! activation も同じものを呼ぶ。
//!
//! - CLAUDE.md、skills、scripts: ソースが正。内容を比べ、違うファイルを上書きする（nix store のソースも ~/.claude 側も
//!   mtime が 1 になり、サイズと mtime では同じサイズの変更を見落とすため。比べた案は
//!   <https://github.com/tagawa0525/nixfiles/issues/566>）
//! - commands: 既にあるファイルは上書きしない（ユーザーが手で直したもの）
//! - ソースに無いファイルは、前の同期の一覧（`~/.claude/.claude-sync-manifest`）にある skills、scripts のファイルだけを
//!   消す（リポジトリから消した物が残らない）。一覧に無い、手で追加したものは消さない。一覧が無い初回は消さずに作る
//! - 引数なし: ホームの下の nix/claude-harness（ハーネスの clone）から同期する。clone なら、既定のブランチで、同期する
//!   場所に未コミットの変更が無ければ `git pull --ff-only` で最新にしてから同期し、どれかに当たれば止める（古いバージョンや
//!   書きかけで、rebuild の配布した新しいバージョンを黙って上書きしない）。clone でなければ（.git が無い）、そのまま同期する
//! - 引数あり: pull せず、その場所の今の内容を同期する（worktree で修正を試す、activation、pull できないとき）
//!
//! - HOME_FILES（markdownlint の設定、ja-terms の共通の辞書）: ~/.claude の外のホームの下に置く。ソースが正で、内容が
//!   違えば上書きする（ADR-0093、ADR-0097）
//!
//! ソースのディレクトリは dot なしの claude と config（ADR-0094）。ソースのリポジトリの .claude は、そのリポジトリの
//! プロジェクトの設定なので読まない
//!
//! 外部のスキル（flake の input）は、rebuild の activation だけが配布する。
//!
//! 環境の層（ADR-0111）: `--site <層>` で渡した層（共通のハーネスと同じ形の claude を持つディレクトリ）を、共通の分の
//! 上に重ねる。層の CLAUDE.md は共通の CLAUDE.md の後ろにつなげ、層の skills と scripts は追加する。共通と同じパスの
//! ファイルが層にあれば、どちらが効いているか分からなくなるので、何も変えずに止める。渡した層は
//! `~/.claude/.claude-sync-site` に記録し、層を渡さない次の同期（activation、claude-sync）も重ねる。`--no-site` で
//! 記録を消す（層の配布したファイルは一覧から消える）。記録した層が無くなれば、黙って層を除外せずに止める。
//!
//! 記録した層が clone なら、作業ツリーでなく origin の既定のブランチのコミットから配布する（ユーザーの決定 2026-12-10。
//! 層の clone で作業中でも、activation と同期が書きかけを配布せず、止まりもしない）。引数なしの同期は、層を fetch して
//! から配布する。--site で渡した層と clone でない層は、作業ツリーのまま配布する（書きかけの層をその回だけ試すため）。
//! 配布した層は ~/.claude/.claude-sync-site-snapshot にコピーし、settings もそこの claude-settings.json を読む

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// ソースのリポジトリの、~/.claude への配布元のディレクトリ
const SOURCE: &str = "claude";

/// 同期の場所（SOURCE と ~/.claude の下の名前）と、既にあるファイルを上書きするか
const PLACES: [(&str, bool); 4] = [
    ("CLAUDE.md", true),
    ("commands", false),
    ("skills", true),
    ("scripts", true),
];

/// ~/.claude の外に置くファイル（ソースのリポジトリの先頭からの相対パスと、ホームからの相対パス。`/` 区切り）。
/// ソースが正で、内容が違えば上書きする。行き先が symlink（home-manager が置いていた store への link）なら、辿らず
/// 通常のファイルに置き換える。ソースが無ければ何もしない。markdownlint の設定は ~/.config/markdownlint/config を
/// markdownlint-cli が読む（0.50.0 で確認。config.json は読まれない。ADR-0093）。ja-terms の共通の辞書は、ja-terms が
/// ビルドに埋めずにここから読む（規則を追加すると、ビルドし直さずに sync だけで効く。ソースは crate のテストも読むので
/// crate の中に置く。ADR-0097）
const HOME_FILES: [(&str, &str); 2] = [
    ("config/markdownlint/config", ".config/markdownlint/config"),
    ("crates/ja-terms/prh.yml", ".config/ja-terms/prh.yml"),
];

/// 配布したファイルの一覧（~/.claude の下。1 行 1 パス、~/.claude からの相対で `/` 区切り）
const MANIFEST: &str = ".claude-sync-manifest";

/// 一覧に載せて、ソースから消えたら消す場所。commands はユーザーが手で直すので、載せない
const MANAGED: [&str; 2] = ["skills", "scripts"];

/// 記録した環境の層のパス（~/.claude の下。1 行）
const SITE_RECORD: &str = ".claude-sync-site";

/// 配布した層のコピー（~/.claude の下。settings が claude-settings.json を読む）
const SITE_SNAPSHOT: &str = ".claude-sync-site-snapshot";

/// 層の設定のファイル（層のルート。共通のハーネスの claude-settings.json と同じ置き場所。settings が重ねる）
pub const SITE_SETTINGS: &str = "claude-settings.json";

/// 層の、共通の分の上に重ねる場所（CLAUDE.md はつなげるので別に扱う）
const SITE_PLACES: [&str; 2] = ["skills", "scripts"];

/// 環境の層の指定
pub enum Site<'a> {
    /// 記録した層を使う（無ければ層なし）
    Recorded,
    /// この層を使い、記録する
    Use(&'a Path),
    /// この層の作業ツリーをこの回だけ配布し、記録は変えない（書きかけの層の worktree を試す）
    Try(&'a Path),
    /// 記録を消し、層なしで同期する
    Forget,
}

/// 止める理由（標準エラーに出す行）
pub struct Stop(pub Vec<String>);

fn stop(lines: &[String]) -> Stop {
    Stop(lines.to_vec())
}

pub fn run(home: &Path, source: Option<&Path>, site: Site) -> Result<(), Stop> {
    // 空の引数は引数なしと同じ（空の変数を渡した claude-sync "$REPO" で、今のディレクトリの claude を同期しない）
    let source = source.filter(|s| !s.as_os_str().is_empty());
    let repo = source.map_or_else(|| home.join("nix/claude-harness"), Path::to_path_buf);
    let to = home.join(".claude");
    let site_dir = site_dir(&to, &site)?;
    // 共通の clone は引数なしの同期でだけ最新にする（ソースを渡せば、その内容のまま）
    if source.is_none() && repo.join(".git").exists() {
        let places: Vec<String> = PLACES
            .iter()
            .map(|(n, _)| format!("{SOURCE}/{n}"))
            .chain(HOME_FILES.iter().map(|(rel, _)| (*rel).to_string()))
            .collect();
        let as_is = format!("claude-sync {}", repo.display());
        let default = check_clone(&repo, &as_is, &places)?;
        fast_forward(&repo, &as_is, &default)?;
    }
    // 配布する層のコピー。記録した層の clone はコミットから、ほかは作業ツリーから作る
    fs::create_dir_all(&to).map_err(|e| io_stop(&to, &e))?;
    // 作業のディレクトリは名前に pid を入れる（同時に走る同期と、作業中のコピーを消し合わない。置き換えの瞬間の競合は
    // 残る）。どの経路で終わっても消す（実行ごとの名前なので、残すと次の同期は消さない）
    let snapshot_new = to.join(format!("{SITE_SNAPSHOT}.new-{}", std::process::id()));
    let _ = fs::remove_dir_all(&snapshot_new);
    let _cleanup = RemoveOnDrop(snapshot_new.clone());
    if let Some(dir) = &site_dir {
        if matches!(site, Site::Recorded) && has_origin(dir)? {
            export_origin_default(dir, source.is_none(), &snapshot_new)?;
        } else {
            copy_working_tree(dir, &snapshot_new)?;
        }
    }
    let from = repo.join(SOURCE);
    if !from.is_dir() {
        return Err(stop(&[
            format!("❌ ソースが見つかりません: {}", from.display()),
            "Usage: claude-setup sync [source-repo] [--site <site-repo> | --try-site <dir> | --no-site]".to_string(),
        ]));
    }
    let site_from = site_dir.as_ref().map(|_| snapshot_new.join(SOURCE));
    let old_manifest = fs::read_to_string(to.join(MANIFEST)).ok();
    if let Some(site_from) = &site_from {
        if !site_from.is_dir() {
            return Err(stop(&[format!(
                "❌ 環境の層のソース（claude）が見つかりません: {}",
                site_dir
                    .as_ref()
                    .map_or_else(String::new, |d| d.display().to_string())
            )]));
        }
        check_overlaps(&from, site_from)?;
        check_unowned(&to, site_from, old_manifest.as_deref().unwrap_or(""))?;
    }
    // 層の CLAUDE.md をつなげた内容は、~/.claude に何か書く前に作る（共通の CLAUDE.md を読めなければ、何も変えずに止める）
    let site_claude_md = site_from
        .as_ref()
        .map(|f| f.join("CLAUDE.md"))
        .filter(|p| p.is_file());
    let layered_claude_md = site_claude_md
        .as_ref()
        .map(|site_md| layered_claude_md(&from.join("CLAUDE.md"), site_md))
        .transpose()?;
    let mut delivered = Vec::new();
    for (name, overwrite) in PLACES {
        // 層の CLAUDE.md があれば、共通の分とつなげて下で 1 度に書く（共通の分だけの CLAUDE.md を見せない）
        if name == "CLAUDE.md" && site_claude_md.is_some() {
            continue;
        }
        let (src, dest) = (from.join(name), to.join(name));
        // ソースに無いファイルと場所（前のバージョンの nix store から読むだけでコピーしたもの）も、ユーザーと次の同期が書ける
        // ようにする（chmod -R u+w は 4 つの場所に当てていた）
        if !src.exists() {
            writable_place(&dest);
            continue;
        }
        copy_place(&src, &dest, overwrite)?;
        writable_place(&dest);
        if MANAGED.contains(&name) {
            list_files(&src, name, &mut delivered)?;
        }
        let kept = if overwrite {
            ""
        } else {
            "（既存ファイルは保持）"
        };
        println!("✅ {name} synced{kept}");
    }
    if let Some(site_from) = &site_from {
        for name in SITE_PLACES {
            let (src, dest) = (site_from.join(name), to.join(name));
            if !src.exists() {
                continue;
            }
            copy_place(&src, &dest, true)?;
            writable_place(&dest);
            list_files(&src, name, &mut delivered)?;
        }
        if let Some(text) = &layered_claude_md {
            write_text(&to.join("CLAUDE.md"), text)?;
        }
        println!("✅ 環境の層を重ねました: {}", site_from.display());
    }
    for (source_rel, home_rel) in HOME_FILES {
        let src = repo.join(source_rel);
        if !src.exists() {
            continue;
        }
        let dest = home.join(home_rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| io_stop(parent, &e))?;
        }
        copy(&src, &dest, true)?;
        println!("✅ {home_rel} synced");
    }
    delivered.sort();
    if let Some(old) = old_manifest {
        // 消せなかった行は一覧に残し、次の同期でもう 1 度試す
        delivered.extend(remove_dropped(&to, &old, &delivered));
        delivered.sort();
        delivered.dedup();
    }
    let text: String = delivered.iter().map(|p| format!("{p}\n")).collect();
    replace_with(&to.join(MANIFEST), |tmp| fs::write(tmp, &text))
        .map_err(|e| io_stop(&to.join(MANIFEST), &e))?;
    // コピーを置き換える（settings と hook が読む。層が無ければ消す）。--try-site の回は、記録した層のコピーを残し、
    // 試したコピーを消す（試した層の設定を、記録した層のものとして settings に入れない）
    if matches!(site, Site::Try(_)) {
        let _ = fs::remove_dir_all(&snapshot_new);
        return finish(&from, &to);
    }
    // 古いコピーを脇に退けてから新しいコピーを置き、その後で古いコピーを消す（置けなかったとき、コピーが無い状態を残さない）
    let snapshot = to.join(SITE_SNAPSHOT);
    let snapshot_old = to.join(format!("{SITE_SNAPSHOT}.old-{}", std::process::id()));
    let _ = fs::remove_dir_all(&snapshot_old);
    if snapshot.exists() {
        fs::rename(&snapshot, &snapshot_old).map_err(|e| io_stop(&snapshot, &e))?;
    }
    if snapshot_new.exists()
        && let Err(e) = fs::rename(&snapshot_new, &snapshot)
    {
        let _ = fs::rename(&snapshot_old, &snapshot);
        return Err(io_stop(&snapshot, &e));
    }
    let _ = fs::remove_dir_all(&snapshot_old);
    record_site(&to, &site)?;
    if !matches!(site, Site::Recorded) {
        println!(
            "NOTE: 層の設定（claude-settings.json の permissions.allow と env）を settings.json に反映するには、claude-setup settings を再実行する（NixOS では、rebuild が通った後に今の home-manager の generation の activate を実行し直す。構成が同じ rebuild では走らず、activate は lock のバージョンの共通のハーネスを同期し直すので、rebuild が止まって claude-sync だけを先に実行した間は実行しない。Windows と NixOS でない Linux では scripts/install.sh）"
        );
    }
    finish(&from, &to)
}

/// 同期の終わりの報告
fn finish(from: &Path, to: &Path) -> Result<(), Stop> {
    println!(
        "🎉 Claude Code 設定を同期しました: {} → {}",
        from.display(),
        to.display()
    );
    Ok(())
}

/// 使う環境の層のディレクトリ。--site の層は絶対パスにする（記録して、別の cwd の次の同期でも同じ層を指す）。
/// 記録した層が無くなっていれば止める（黙って層を除外すると、層の規則とスキルが消えたことに気付けない）
fn site_dir(to: &Path, site: &Site) -> Result<Option<PathBuf>, Stop> {
    match site {
        Site::Forget => Ok(None),
        Site::Try(dir) => std::path::absolute(dir)
            .map(Some)
            .map_err(|e| read_stop(dir, &e)),
        Site::Use(dir) => {
            let dir = std::path::absolute(dir).map_err(|e| read_stop(dir, &e))?;
            // nix store の層は記録しない。activation が store の層を渡すと clone の記録を上書きし、GC の後に同期が止まる。
            // activation は --site を渡さず、ユーザーが 1 度記録した clone を使う。リンク（nix build の result など）は
            // 辿った先で判定する
            let resolved = fs::canonicalize(&dir)
                .ok()
                .or_else(|| fs::read_link(&dir).ok())
                .unwrap_or_else(|| dir.clone());
            if dir.starts_with("/nix/store") || resolved.starts_with("/nix/store") {
                return Err(stop(&[
                    // リンクなら、止めた理由が分かるようリンクの先も示す
                    format!(
                        "❌ nix store の層は記録しません: {}（{}）",
                        dir.display(),
                        resolved.display()
                    ),
                    "   層の clone を claude-setup sync --site <clone> で 1 度記録し、activation には --site を渡しません".to_string(),
                ]));
            }
            Ok(Some(dir))
        }
        Site::Recorded => {
            // 記録が無いときだけ層なし。読めない記録（権限、ディレクトリ、UTF-8 でない）で層を黙って除外しない
            let record = to.join(SITE_RECORD);
            let text = match fs::read_to_string(&record) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(read_stop(&record, &e)),
            };
            let dir = PathBuf::from(text.trim_end_matches(['\n', '\r']));
            if dir.as_os_str().is_empty() {
                return Ok(None);
            }
            if !dir.is_dir() {
                return Err(stop(&[
                    format!(
                        "❌ 記録した環境の層がありません: {}（{} の記録）",
                        dir.display(),
                        to.join(SITE_RECORD).display()
                    ),
                    "   層を置き直すか、別の場所なら claude-setup sync --site <層>、層を除外するなら claude-setup sync --no-site を実行します".to_string(),
                ]));
            }
            Ok(Some(dir))
        }
    }
}

/// 記録した環境の層のディレクトリ（settings も層の設定を重ねるのに読む）。記録が無ければ None、記録した層が無ければ止める
pub fn recorded_site(to: &Path) -> Result<Option<PathBuf>, Stop> {
    site_dir(to, &Site::Recorded)
}

/// --site と --no-site の指定を記録する（同期が済んでから。止めた同期は前の記録を残す）
fn record_site(to: &Path, site: &Site) -> Result<(), Stop> {
    let record = to.join(SITE_RECORD);
    match site {
        Site::Recorded | Site::Try(_) => Ok(()),
        Site::Forget => match fs::remove_file(&record) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_stop(&record, &e)),
            _ => Ok(()),
        },
        Site::Use(dir) => {
            let dir = std::path::absolute(dir).map_err(|e| read_stop(dir, &e))?;
            let text = format!("{}\n", dir.display());
            replace_with(&record, |tmp| fs::write(tmp, &text)).map_err(|e| io_stop(&record, &e))
        }
    }
}

/// 共通のソースと層のソースが、skills と scripts の同じパスにファイルを持てば止める（層のファイルで共通の分を
/// 黙って上書きしない）。~/.claude には何も書かない前に確かめる。片方のファイルの場所に他方のディレクトリがあるもの
/// （コピーがファイルとディレクトリを入れ替える）と、大文字と小文字だけが違うもの（Windows と macOS のファイル
/// システムでは同じファイル）も重なりに数える
fn check_overlaps(common: &Path, site: &Path) -> Result<(), Stop> {
    let (mut common_files, mut site_files) = (Vec::new(), Vec::new());
    for name in SITE_PLACES {
        if common.join(name).exists() {
            list_files(&common.join(name), name, &mut common_files)?;
        }
        if site.join(name).exists() {
            list_files(&site.join(name), name, &mut site_files)?;
        }
    }
    // 単位は skills と scripts の下のいちばん上の名前（スキルのディレクトリ、スクリプトのファイルかディレクトリ）。
    // 大文字と小文字は ASCII の範囲で畳む（スキルとスクリプトの名前は ASCII で書く。NTFS と APFS の畳み方と、ASCII の
    // ほかでは食い違いうる）
    let unit = |f: &str| {
        f.splitn(3, '/')
            .take(2)
            .collect::<Vec<_>>()
            .join("/")
            .to_ascii_lowercase()
    };
    let common_units: Vec<String> = common_files.iter().map(|f| unit(f)).collect();
    // 示すのは層の元のパス（層の作者が名前を変えるファイル）
    let mut overlaps: Vec<&String> = site_files
        .iter()
        .filter(|f| common_units.contains(&unit(f)))
        .collect();
    overlaps.sort();
    if overlaps.is_empty() {
        return Ok(());
    }
    let mut lines = vec![format!(
        "❌ 環境の層（{}）が、共通のハーネスと同じ名前のスキルかスクリプトを持っています。どちらが効いているか分からなくなるので、何も変えずに止めます:",
        site.display()
    )];
    lines.extend(overlaps.iter().map(|f| format!("   {f}")));
    lines.push("   層のスキルかスクリプトの名前を変えてから、もう一度実行します".to_string());
    Err(stop(&lines))
}

/// 戻るときにディレクトリを消す（層の作業のコピーを、失敗した経路でも残さない）
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 層が origin の remote を持つ clone か（持たない repository と、clone でない層は作業ツリーから配布する）。.git があって
/// git が失敗すれば（safe.directory の拒否、壊れた .git）、origin が無いとはみなさず止める（作業ツリーの書きかけを
/// 配布しない）
fn has_origin(dir: &Path) -> Result<bool, Stop> {
    if !dir.join(".git").exists() {
        return Ok(false);
    }
    // activation の PATH に git が無いと、下の git の失敗は何も出さないので、理由を先に出す
    if let Err(e) = Command::new("git").arg("--version").output() {
        return Err(stop(&[format!(
            "❌ git を起動できません（{e}）。環境の層 {} を読めないので、ここで止めます",
            dir.display()
        )]));
    }
    let Some(remotes) = git_out(dir, &["remote"]) else {
        return Err(stop(&[format!(
            "❌ 環境の層 {} を git で読めません（上の git の出力を参照）。書きかけを配布しないよう、ここで止めます",
            dir.display()
        )]));
    };
    Ok(remotes.lines().any(|r| r == "origin"))
}

/// 記録した層の clone の、origin の既定のブランチのコミットの claude と claude-settings.json を dest に書き出す（clone の
/// 作業ツリーと index は触らない）。fetch なら先に origin を fetch する（引数なしの同期。activation はネットワークに
/// つながず、手元の origin の ref を使う）。既定のブランチは origin/HEAD から決め、無ければ推さずに止める
fn export_origin_default(repo: &Path, fetch: bool, dest: &Path) -> Result<(), Stop> {
    let shown = repo.display();
    // activation の PATH に git が無いと、下の git の失敗は何も出さないので、理由を先に出す
    if let Err(e) = Command::new("git").arg("--version").output() {
        return Err(stop(&[format!(
            "❌ git を起動できません（{e}）。環境の層 {shown} のコミットを書き出せないので、ここで止めます"
        )]));
    }
    if fetch && git_out(repo, &["fetch", "-q", "origin"]).is_none() {
        return Err(stop(&[format!(
            "❌ 環境の層 {shown} を git fetch できません（上の git の出力を参照）。古い層を配布しないよう、ここで止めます"
        )]));
    }
    // 完全な名前で使う（短い名前は、同じ名前のローカルのブランチかタグと取り違えうる）
    let Some(rev) = git_quiet(repo, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])
        .filter(|r| !r.is_empty())
    else {
        return Err(stop(&[
            format!(
                "❌ 環境の層 {shown} の origin の既定のブランチ（refs/remotes/origin/HEAD）が分かりません。別のブランチを配布しないよう、推さずに止めます"
            ),
            format!("   git -C {shown} remote set-head origin -a で決めてから、もう一度実行します"),
        ]));
    };
    fs::create_dir_all(dest).map_err(|e| io_stop(dest, &e))?;
    // claude だけを別の index に読み、dest/claude の下に書き出す。index は dest の外に置く（層の追跡したファイルと
    // 名前がぶつからない）
    // 名前に pid を入れ、前に残っていれば消してから使う（中断した同期の index と、同時に走る同期の index に当たらない）
    let index = dest.with_extension(format!("index-{}", std::process::id()));
    let _ = fs::remove_file(&index);
    let prefix = format!("{}/", dest.display().to_string().replace('\\', "/"));
    let exported = git(repo)
        .env("GIT_INDEX_FILE", &index)
        .args([
            "read-tree",
            &format!("--prefix={SOURCE}/"),
            &format!("{rev}:{SOURCE}"),
        ])
        .stderr(Stdio::inherit())
        .status()
        .is_ok_and(|s| s.success())
        && git(repo)
            .env("GIT_INDEX_FILE", &index)
            .args(["checkout-index", "-a", "-f", &format!("--prefix={prefix}")])
            .stderr(Stdio::inherit())
            .status()
            .is_ok_and(|s| s.success());
    let _ = fs::remove_file(&index);
    if !exported {
        return Err(stop(&[format!(
            "❌ 環境の層 {shown} の {rev} の {SOURCE} を書き出せません（上の git の出力を参照）。ここで止めます"
        )]));
    }
    // 層の設定は、コミットにあるときだけ書き出す
    let settings_rev = format!("{rev}:{SITE_SETTINGS}");
    if git_quiet(repo, &["cat-file", "-e", &settings_rev]).is_some() {
        let out = git(repo)
            .args(["show", &settings_rev])
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| read_stop(repo, &e))?;
        if !out.status.success() {
            return Err(stop(&[format!(
                "❌ 環境の層 {shown} の {settings_rev} を読めません（上の git の出力を参照）"
            )]));
        }
        let path = dest.join(SITE_SETTINGS);
        fs::write(&path, &out.stdout).map_err(|e| io_stop(&path, &e))?;
    }
    println!(
        "📥 {shown}: {rev} {}",
        git_out(repo, &["rev-parse", "--short", &rev]).unwrap_or_default()
    );
    Ok(())
}

/// 層の作業ツリー（claude と claude-settings.json）を dest にコピーする
fn copy_working_tree(dir: &Path, dest: &Path) -> Result<(), Stop> {
    fs::create_dir_all(dest).map_err(|e| io_stop(dest, &e))?;
    for name in [SOURCE, SITE_SETTINGS] {
        if dir.join(name).exists() {
            copy(&dir.join(name), &dest.join(name), true)?;
        }
    }
    Ok(())
}

/// 層のスキルとスクリプトの名前が、~/.claude に既にあって、前の同期が配布していない（一覧に無い）もの（ユーザーが置いた
/// スキル、Nix の activation が置く外部のスキル）と重なれば止める（層が黙って上書きし、後で一覧から消さない）
/// Nix の外部のスキルは、同期より前に ~/.claude にあるときだけ見つかる（同期の後に activation が置くものと、層のスキルを
/// 配布した後に加えたものは見つからない。ADR-0111 の帰結の既知の隙間）
fn check_unowned(to: &Path, site: &Path, manifest: &str) -> Result<(), Stop> {
    let mut site_files = Vec::new();
    for name in SITE_PLACES {
        if site.join(name).exists() {
            list_files(&site.join(name), name, &mut site_files)?;
        }
    }
    let unit = |f: &str| f.splitn(3, '/').take(2).collect::<Vec<_>>().join("/");
    let mut units: Vec<String> = site_files.iter().map(|f| unit(f)).collect();
    units.sort();
    units.dedup();
    let owned = |u: &str| {
        let u = u.to_ascii_lowercase();
        manifest.lines().any(|l| {
            let l = l.to_ascii_lowercase();
            l == u || l.starts_with(&format!("{u}/"))
        })
    };
    // ~/.claude の側の名前は、大文字と小文字を ASCII の範囲で畳んで比べる（Windows と macOS では同じパス）
    let existing = |u: &str| -> Option<String> {
        let (place, name) = u.split_once('/')?;
        fs::read_dir(to.join(place))
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.eq_ignore_ascii_case(name))
            .map(|n| format!("{place}/{n}"))
    };
    let unowned: Vec<String> = units
        .iter()
        .filter_map(|u| existing(u))
        .filter(|u| !owned(u))
        .collect();
    if unowned.is_empty() {
        return Ok(());
    }
    let mut lines = vec![format!(
        "❌ 環境の層のスキルかスクリプトと同じ名前のものが、{} に既にあります（同期が配布したものでない。ユーザーか Nix の外部のスキル）。上書きしないよう、何も変えずに止めます:",
        to.display()
    )];
    lines.extend(unowned.iter().map(|u| format!("   {u}")));
    lines.push(
        "   層の名前を変えるか、~/.claude の側のものを片付けてから、もう一度実行します".to_string(),
    );
    Err(stop(&lines))
}

/// 記録した層の設定のファイル（settings が重ねる）。同期が書いたコピーから読む（記録した層の clone なら、コミット済みの
/// 内容）。記録が無いか、層に設定が無ければ None。記録があってコピーが無ければ止める（同期の前の作業ツリーを読まない）
pub fn site_settings(to: &Path) -> Result<Option<PathBuf>, Stop> {
    if recorded_site(to)?.is_none() {
        return Ok(None);
    }
    let snapshot = to.join(SITE_SNAPSHOT);
    if !snapshot.is_dir() {
        return Err(stop(&[format!(
            "❌ 環境の層のコピー {} がありません。先に claude-setup sync を実行します",
            snapshot.display()
        )]));
    }
    Ok(Some(snapshot.join(SITE_SETTINGS)).filter(|p| p.is_file()))
}

/// 共通の CLAUDE.md の後ろに、空行を挟んで層の CLAUDE.md をつなげた内容。共通の CLAUDE.md が無ければ層の分だけ、
/// 読めなければ（権限、UTF-8 でない）止める（共通の規則を落とした CLAUDE.md を書かない）
fn layered_claude_md(common: &Path, site: &Path) -> Result<String, Stop> {
    let mut text = match fs::read_to_string(common) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(read_stop(common, &e)),
    };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&fs::read_to_string(site).map_err(|e| read_stop(site, &e))?);
    Ok(text)
}

/// text を dest に置く（内容が同じで symlink でなければ書かない）
fn write_text(dest: &Path, text: &str) -> Result<(), Stop> {
    if fs::symlink_metadata(dest).is_ok_and(|m| !m.file_type().is_symlink())
        && fs::read_to_string(dest).is_ok_and(|old| old == text)
    {
        return Ok(());
    }
    replace_with(dest, |tmp| fs::write(tmp, text)).map_err(|e| io_stop(dest, &e))
}

/// src の下のファイルと symlink（ディレクトリは含めない。symlink は辿らない）の、配布元（claude）からの相対パス（prefix
/// から始まる、`/` 区切り）を out に追加する。ソースの場所そのものがディレクトリを指すリンクなら内容を数える
fn list_files(src: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), Stop> {
    let entries = fs::read_dir(src).map_err(|e| read_stop(src, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| read_stop(src, &e))?;
        let rel = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| read_stop(&entry.path(), &e))?;
        if meta.is_dir() {
            list_files(&entry.path(), &rel, out)?;
        } else if copied(&entry.path(), &meta) {
            out.push(rel);
        }
    }
    Ok(())
}

/// copy が ~/.claude に実際に置くファイルか（置かない物を一覧に載せると、そこにあるユーザーのファイルを、ソースから
/// 消えたときに消してしまう）。Windows はディレクトリを指す symlink を置かない（copy_link）
fn copied(src: &Path, meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        let _ = (src, meta);
        true
    }
    #[cfg(not(unix))]
    {
        !(meta.file_type().is_symlink() && fs::metadata(src).is_ok_and(|m| m.is_dir()))
    }
}

/// 前の一覧にあって、今配布した物に無いファイルを、to の下から消す。消せなくても同期は止めない（次の同期でもう 1 度
/// 試す）が、理由は標準エラーに出す。一覧の行は信用しない: skills、scripts の下の相対パスだけを受け、途中に
/// symlink があれば辿らずに飛ばす。消すのはファイルと symlink そのものだけで、空になった親のディレクトリも消す
fn remove_dropped(to: &Path, old: &str, delivered: &[String]) -> Vec<String> {
    remove_dropped_with(to, old, delivered, remove_link)
}

/// remove_dropped の、消す操作を差し替えられる形。消せなかった行を返す
fn remove_dropped_with(
    to: &Path,
    old: &str,
    delivered: &[String],
    remove: impl Fn(&Path) -> std::io::Result<()>,
) -> Vec<String> {
    let mut failed = Vec::new();
    for line in old.lines() {
        if delivered.binary_search_by(|d| d.as_str().cmp(line)).is_ok() {
            continue;
        }
        let Some(path) = safe_path(to, line) else {
            continue;
        };
        match fs::symlink_metadata(&path) {
            Ok(m) if !m.is_dir() => {}
            _ => continue,
        }
        if let Err(e) = remove(&path) {
            eprintln!("⚠️ {} を消せません（{e}）", path.display());
            failed.push(line.to_string());
            continue;
        }
        // 空になった親を、場所（skills など）の手前まで消す。内容があれば remove_dir が失敗して止まる
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if MANAGED.iter().any(|m| dir == to.join(m)) || fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    failed
}

/// 一覧の 1 行を、to の下の消してよいパスにする。skills か scripts の下の、`..` や絶対パスを含まない相対パスで、
/// to から途中のどの親も symlink でないものだけ（Windows の `\` も区切りに数えて拒否する）
fn safe_path(to: &Path, line: &str) -> Option<PathBuf> {
    if line.contains(['\\', '\0']) {
        return None;
    }
    let parts: Vec<&str> = line.split('/').collect();
    if parts.len() < 2
        || !MANAGED.contains(&parts[0])
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    let mut path = to.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        // 最後の項目は symlink そのものを消すので許し、親だけを辿らない
        if i + 1 < parts.len() && fs::symlink_metadata(&path).ok()?.file_type().is_symlink() {
            return None;
        }
    }
    Some(path)
}

fn io_stop(path: &Path, e: &std::io::Error) -> Stop {
    stop(&[format!("❌ {} を書けません（{e}）", path.display())])
}

/// git がリポジトリを指すのに読む環境変数（git rev-parse --local-env-vars。1 度だけ聞く）
fn local_env_vars() -> &'static [String] {
    static VARS: OnceLock<Vec<String>> = OnceLock::new();
    VARS.get_or_init(|| {
        Command::new("git")
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// git を、引き継いだリポジトリの環境変数（git の hook の中の GIT_DIR など）を取り除いて作る
fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    for name in local_env_vars() {
        command.env_remove(name);
    }
    command.arg("-C").arg(repo);
    command
}

/// git の標準出力（失敗なら None。git の標準エラーはユーザーにそのまま見せる）
fn git_out(repo: &Path, args: &[&str]) -> Option<String> {
    let out = git(repo)
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// clone（共通のハーネスか、記録した環境の層）が既定のブランチにいて、配布する場所に未コミットの変更が無いことを確かめ、
/// 既定のブランチの名前を返す。as_is_command は、止めたときに示す、今の内容をそのまま同期するコマンド。places は、
/// 未コミットの変更を見る、配布する場所（clone の先頭から）
fn check_clone(repo: &Path, as_is_command: &str, places: &[String]) -> Result<String, Stop> {
    let shown = repo.display();
    // git を起動できなければ、その理由を出す（下の判定は git の出力を見せて止めるが、起動できないと何も出ない）
    if let Err(e) = Command::new("git").arg("--version").output() {
        return Err(stop(&[format!(
            "❌ git を起動できません（{e}）。{shown} を最新にできないので、ここで止めます"
        )]));
    }
    let as_is = format!(
        "   今の内容をそのまま同期するなら: {as_is_command}（Windows では claude-sync を claude-setup sync に読み替える）"
    );
    // git を実行できない、clone として読めない（safe.directory の拒否、壊れた .git）ときは、下の判定が既定値に
    // 落ちて誤った理由を示すので、先に止める
    if git_out(repo, &["rev-parse", "--git-dir"]).is_none() {
        return Err(stop(&[
            format!(
                "❌ {shown} を git のリポジトリとして読めません（上の出力を参照）。古い内容を同期しないよう、ここで止めます"
            ),
            as_is,
        ]));
    }
    let default = git_quiet(
        repo,
        &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"],
    )
    .map(|r| r.strip_prefix("origin/").unwrap_or(&r).to_string())
    .filter(|r| !r.is_empty())
    .unwrap_or_else(|| "main".to_string());
    let branch = git_quiet(repo, &["symbolic-ref", "--short", "-q", "HEAD"])
        .unwrap_or_else(|| "detached HEAD".to_string());
    if branch != default {
        return Err(stop(&[
            format!(
                "❌ {shown} は {default} でなく {branch} にあります。古い内容を同期しないよう、ここで止めます"
            ),
            format!(
                "   別のセッションがこのブランチで作業中かもしれないので、ここで switch しません（切り替えると、そのセッションの作業中のブランチを黙って入れ替えます）。最新を入れるなら、作業の終わりを待つか、{default} を別の worktree で開いて、そのパスで claude-sync（Windows では claude-setup sync）を実行します"
            ),
            as_is,
        ]));
    }
    // 見るのは同期する場所だけ。追跡していない新しいファイルも、同期されるので数える
    let mut status = vec!["status", "--porcelain", "--untracked-files=all", "--"];
    status.extend(places.iter().map(String::as_str));
    let Some(dirty) = git_out(repo, &status) else {
        return Err(stop(&[
            format!(
                "❌ {shown} の未コミットの変更を調べられません（上の出力を参照）。ここで止めます"
            ),
            as_is,
        ]));
    };
    if !dirty.is_empty() {
        return Err(stop(&[
            format!(
                "❌ {shown} の同期する場所に未コミットの変更があります。書きかけの内容を同期しないよう、ここで止めます"
            ),
            as_is,
        ]));
    }
    Ok(default)
}

/// check_clone で確かめた clone を、git pull --ff-only で既定のブランチ（default）の最新にする
fn fast_forward(repo: &Path, as_is_command: &str, default: &str) -> Result<(), Stop> {
    let shown = repo.display();
    if git_out(repo, &["pull", "-q", "--ff-only"]).is_none() {
        return Err(stop(&[
            format!(
                "❌ {shown} を git pull --ff-only で最新にできません（上の git の出力を参照）。古い内容を同期しないよう、ここで止めます"
            ),
            format!(
                "   今の内容をそのまま同期するなら: {as_is_command}（Windows では claude-sync を claude-setup sync に読み替える）"
            ),
        ]));
    }
    let head = git_out(repo, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    println!("📥 {shown}: {default} {head}");
    Ok(())
}

/// git の標準出力（失敗なら None。標準エラーは見せない。無いことを確かめる問い合わせ）
fn git_quiet(repo: &Path, args: &[&str]) -> Option<String> {
    let out = git(repo).args(args).stderr(Stdio::null()).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// src（ファイル、ディレクトリ、symlink）を dest にコピーする。overwrite なら内容の違うファイルを上書きし、そうで
/// なければ無いファイルだけを追加する。symlink はリンクのままコピーする（rsync -a と同じ。辿ると、親を指すリンクで
/// 止まらない）
fn copy(src: &Path, dest: &Path, overwrite: bool) -> Result<(), Stop> {
    let meta = fs::symlink_metadata(src).map_err(|e| read_stop(src, &e))?;
    if meta.file_type().is_symlink() {
        return copy_link(src, dest, overwrite);
    }
    let dest_meta = fs::symlink_metadata(dest).ok();
    let dest_is_link = dest_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());
    if meta.is_dir() {
        // ~/.claude の側の symlink は辿らない（ユーザーの作業の場所に書かない）。上書きする場所では、ソースのとおりの
        // ディレクトリに置き換え、既存を残す場所（commands）では触らない
        if dest_is_link {
            if !overwrite {
                return Ok(());
            }
            remove_link(dest).map_err(|e| io_stop(dest, &e))?;
        } else if dest_meta.as_ref().is_some_and(|m| !m.is_dir()) {
            // ファイルがディレクトリになった（rsync -a と同じく入れ替える。既存を残す場所では触らない）
            if !overwrite {
                return Ok(());
            }
            fs::remove_file(dest).map_err(|e| io_stop(dest, &e))?;
        }
        fs::create_dir_all(dest).map_err(|e| io_stop(dest, &e))?;
        let entries = fs::read_dir(src).map_err(|e| read_stop(src, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| read_stop(src, &e))?;
            copy(&entry.path(), &dest.join(entry.file_name()), overwrite)?;
        }
        return Ok(());
    }
    if dest_meta.is_some() && !overwrite {
        return Ok(());
    }
    // 行き先が symlink なら、内容が同じでもソースのとおりのファイルに置き換える
    if dest_meta.is_some() && !dest_is_link && same(src, dest) {
        same_mode(&meta, dest);
        return Ok(());
    }
    // ディレクトリがファイルになった。空なら入れ替える（rsync -a と同じ。空でないディレクトリは消さずに止める）
    if dest_meta
        .as_ref()
        .is_some_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        fs::remove_dir(dest).map_err(|e| io_stop(dest, &e))?;
    }
    replace_file(src, dest)
}

/// src の内容を dest に置く。隣の一時のファイルに書いてから名前を付け替える（同期の間に読むほかのセッションに、
/// 消えたファイルや書きかけのファイルを見せない。書けなければ前のバージョンを残す）
fn replace_file(src: &Path, dest: &Path) -> Result<(), Stop> {
    replace_with(dest, |tmp| fs::copy(src, tmp).map(|_| ())).map_err(|e| io_stop(dest, &e))
}

/// fill で隣の隠れた一時のファイル（`.<名前>.claude-setup-<pid>`）を書き、dest に名前を付け替える。失敗したら
/// 一時のファイルを消し、dest は前のバージョンのまま残す
pub fn replace_with(
    dest: &Path,
    fill: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dest.with_file_name(format!(".{name}.claude-setup-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let replaced = fill(&tmp).and_then(|()| {
        writable(&tmp);
        // Windows は読むだけの属性のファイルの上に名前を付け替えられない
        writable(dest);
        fs::rename(&tmp, dest)
    });
    if replaced.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    replaced
}

/// symlink を消す（Windows のディレクトリを指すリンクとジャンクションは remove_dir で消す）
fn remove_link(path: &Path) -> std::io::Result<()> {
    fs::remove_file(path).or_else(|_| fs::remove_dir(path))
}

/// いちばん上の場所（skills など）の同期。rsync -a "$SRC/skills/" "$DEST/skills/" と同じく、ソースの場所が
/// ディレクトリを指すリンクなら内容を、~/.claude の場所がディレクトリを指すリンクならその中に同期する
fn copy_place(src: &Path, dest: &Path, overwrite: bool) -> Result<(), Stop> {
    if !fs::metadata(src).is_ok_and(|m| m.is_dir()) {
        return copy(src, dest, overwrite);
    }
    fs::create_dir_all(dest).map_err(|e| io_stop(dest, &e))?;
    let entries = fs::read_dir(src).map_err(|e| read_stop(src, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| read_stop(src, &e))?;
        copy(&entry.path(), &dest.join(entry.file_name()), overwrite)?;
    }
    Ok(())
}

/// いちばん上の場所に writable_tree を当てる（chmod -R u+w と同じく、場所そのもののリンクは辿る）
fn writable_place(dest: &Path) {
    if fs::metadata(dest).is_ok_and(|m| m.is_dir())
        && let Ok(entries) = fs::read_dir(dest)
    {
        writable(dest);
        for entry in entries.flatten() {
            writable_tree(&entry.path());
        }
    } else {
        writable_tree(dest);
    }
}

/// 内容の同じファイルの mode を、ソースに合わせる（rsync -a と同じ。実行の bit だけを追加したコミット）。所有者の
/// 書き込み権限は追加したままにする
fn same_mode(src: &fs::Metadata, dest: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let want = src.permissions().mode() | 0o200;
        if fs::metadata(dest).is_ok_and(|m| m.permissions().mode() & 0o7777 != want & 0o7777) {
            let _ = fs::set_permissions(dest, fs::Permissions::from_mode(want));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest);
    }
}

/// symlink をリンクのままコピーする（Windows はリンクを作るのに権限が要るので、ファイルを指すリンクは行き先の
/// 内容をコピーし、ディレクトリを指すリンクは飛ばす）
fn copy_link(src: &Path, dest: &Path, overwrite: bool) -> Result<(), Stop> {
    let target = fs::read_link(src).map_err(|e| read_stop(src, &e))?;
    if let Ok(existing) = fs::read_link(dest) {
        if !overwrite || existing == target {
            return Ok(());
        }
    } else if fs::symlink_metadata(dest).is_ok() && !overwrite {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // ディレクトリが symlink になった。空なら入れ替える（空でないディレクトリは消さずに止める）
        if fs::symlink_metadata(dest).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir(dest).map_err(|e| io_stop(dest, &e))?;
        } else {
            let _ = fs::remove_file(dest);
        }
        std::os::unix::fs::symlink(&target, dest).map_err(|e| io_stop(dest, &e))
    }
    #[cfg(not(unix))]
    {
        if fs::metadata(src).is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        replace_file(src, dest)
    }
}

/// dest の下の、symlink でないファイルとディレクトリのすべてに、所有者の書き込み権限を追加する（chmod -R u+w）
fn writable_tree(dest: &Path) {
    let Ok(meta) = fs::symlink_metadata(dest) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    writable(dest);
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(dest)
    {
        for entry in entries.flatten() {
            writable_tree(&entry.path());
        }
    }
}

fn read_stop(path: &Path, e: &std::io::Error) -> Stop {
    stop(&[format!("❌ {} を読めません（{e}）", path.display())])
}

fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

/// 所有者の書き込み権限を追加する（nix store からコピーした読むだけのファイルを、次の同期とユーザーが書けるように）。実行の
/// bit などほかの bit は、コピーがコピーしたまま残す
fn writable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mode = meta.permissions().mode();
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200));
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// ホームのディレクトリ（HOME、Windows では USERPROFILE。Unix で HOME が空なら passwd のホーム）。空のパスは
/// 無いものとする（今のディレクトリの .claude に同期しない）
pub fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|p| !p.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_entries_that_could_not_be_removed() {
        let dir = std::env::temp_dir().join(format!("sync-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("scripts/locked.sh"), "x").unwrap();
        fs::write(dir.join("scripts/free.sh"), "x").unwrap();
        let failed = remove_dropped_with(&dir, "scripts/free.sh\nscripts/locked.sh\n", &[], |p| {
            if p.ends_with("locked.sh") {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                fs::remove_file(p)
            }
        });
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(failed, vec!["scripts/locked.sh".to_string()]);
    }
}
