//! `ja-terms staged`: ステージしたファイルの崩れた日本語の語を検査する（ADR-0014、ADR-0085）。グローバルの pre-commit が
//! 呼ぶ。
//!
//! - 見るのはステージした内容（作業ツリーではない）の、Markdown とテキストとコードのファイル（拡張子は
//!   [`ja_terms::report::syntax_of`]。大文字と小文字を問わない）。prh の辞書（prh.yml）は誤った語を並べるので除外する
//! - symlink の行き先とサブモジュール（gitlink）は文章ではないので除外する
//! - ステージした `.textlintignore` に挙げたファイルを除外する。書き方は gitignore と同じなので、git 自身に当てさせる
//! - 辞書を渡されなければ、ステージしたリポジトリの辞書（`.ja-terms/prh.yml`）に共通の辞書を重ねる（ADR-0096）。コミットに
//!   入る内容を、そのコミットに入る辞書で検査する（作業ツリーの辞書は読まない）
//! - リポジトリの辞書を変えるコミットでは、重ねると外れる共通の規則のうち、リポジトリの辞書に同じ pattern の規則の無い
//!   もの（[`ja_terms::overrides`] の `REPLACED: ` の行）を通知する。置き換えは意図したものでもありうる（ADR-0096）ので
//!   止めず、辞書を変えないコミットでは、同じ通知を繰り返さないよう出さない
//!
//! 出力は `ja-terms check` と同じ形で、パスはリポジトリの直下からのもの（どのディレクトリで呼んでも同じ）。終了コード: 0 = 崩れた語が無い、
//! 1 = 崩れた語がある、2 = 検査できなかった

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use ja_terms::Dictionary;
use ja_terms::overrides::overridden;
use ja_terms::repo::{REPO_DICTIONARY, path_from_git};
use ja_terms::report::{self, TEXT_EXTENSIONS};

use crate::{Failure, print};

/// git を実行し、標準出力を返す。top は -C で渡すディレクトリ（リポジトリの直下）
fn git<S: AsRef<OsStr>>(top: Option<&Path>, args: &[S]) -> Result<Vec<u8>, Failure> {
    let mut command = Command::new("git");
    if let Some(top) = top {
        command.arg("-C").arg(top);
    }
    let out = command
        .args(args)
        .output()
        .map_err(|e| Failure(format!("git を起動できない: {e}")))?;
    if !out.status.success() {
        return Err(Failure(format!(
            "git {} が失敗した（{}）: {}",
            args.iter()
                .map(|a| a.as_ref().to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// ステージしたファイルの (パス, ブロブ)。symlink とサブモジュールを除く
fn staged_files(top: &Path) -> Result<Vec<(String, String)>, Failure> {
    let mut pathspecs: Vec<String> = ["md"]
        .iter()
        .chain(TEXT_EXTENSIONS.iter())
        .map(|ext| format!(":(icase,glob)**/*.{ext}"))
        .collect();
    pathspecs.push(":(exclude,glob)**/prh.yml".to_string());
    // --raw -z は「:旧モード 新モード 旧ブロブ 新ブロブ 状態」と「パス」を NUL で区切って並べる。名前の変更は
    // パスを 2 つ並べるので、--no-renames で追加と削除に分けて 1 つにする。T は symlink などから普通の
    // ファイルへの種類の変更
    let mut args = vec![
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--diff-filter=ACMRT",
        "--",
    ];
    args.extend(pathspecs.iter().map(String::as_str));
    let out = git(Some(top), &args)?;
    let mut fields = out.split(|&b| b == 0).filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let Some(meta) = fields.next() {
        let meta = String::from_utf8_lossy(meta);
        let Some(path) = fields.next() else {
            return Err(Failure(format!("git diff --raw の行にパスが無い: {meta}")));
        };
        let parts: Vec<&str> = meta.split_whitespace().collect();
        let [_, mode, _, blob, _] = parts.as_slice() else {
            return Err(Failure(format!("git diff --raw の行を読めない: {meta}")));
        };
        if matches!(*mode, "120000" | "160000") {
            continue;
        }
        files.push((String::from_utf8_lossy(path).into_owned(), blob.to_string()));
    }
    Ok(files)
}

/// インデックスの、直下からのパス name の項目のモード。載っていなければ None
fn staged_mode(top: &Path, name: &str) -> Result<Option<String>, Failure> {
    // 無いことと git の誤り（壊れたインデックスなど）を分けるため、cat-file -e の失敗でなく、インデックスに載って
    // いるかで見る。pathspec はその名前のディレクトリの下のファイルにも当たるので、--stage の項目のパスが
    // name そのもののものだけを見る
    let listed = git(
        Some(top),
        &[
            "ls-files",
            "-z",
            "--stage",
            "--",
            &format!(":(top,literal){name}"),
        ],
    )?;
    let suffix = format!("\t{name}");
    Ok(listed
        .split(|&b| b == 0)
        // 「モード ブロブ ステージ\tパス」
        .find(|entry| entry.ends_with(suffix.as_bytes()))
        .map(|entry| String::from_utf8_lossy(&entry[..6]).into_owned()))
}

/// 普通のファイル（100644 か 100755）のモードか
fn is_regular(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

/// ステージしたリポジトリの辞書に共通の辞書を重ねた辞書（ADR-0096）と、重ねて外れた共通の規則のうち置き換えの行
fn staged_dictionary(top: &Path) -> Result<(Dictionary, Vec<String>), Failure> {
    let repo = match staged_mode(top, REPO_DICTIONARY)? {
        None => None,
        Some(mode) if is_regular(&mode) => {
            let yaml = git(Some(top), &["show", &format!(":{REPO_DICTIONARY}")])?;
            let name = format!("{REPO_DICTIONARY}（ステージしたバージョン）");
            // 作業ツリーの辞書（Dictionary::load）と同じく、UTF-8 でなければ読めないとして止める
            let yaml = String::from_utf8(yaml)
                .map_err(|e| Failure(format!("{name}: 読めない: UTF-8 でない（{e}）")))?;
            Some(Dictionary::parse(&yaml, &name).map_err(|e| Failure(e.to_string()))?)
        }
        Some(mode) => {
            return Err(Failure(format!(
                "ステージした {REPO_DICTIONARY} が普通のファイルでない（モード {mode}）"
            )));
        }
    };
    // Dictionary::layered と同じ重ね方。外れる規則を、重ねる前の 2 つの辞書から数える
    let common = Dictionary::common().map_err(|e| Failure(e.to_string()))?;
    Ok(match repo {
        Some(mut repo) => {
            let replaced = overridden(&repo, &common)
                .iter()
                .filter(|o| o.is_replaced())
                .map(|o| o.line())
                .collect();
            repo.merge(common);
            (repo, replaced)
        }
        None => (common, Vec::new()),
    })
}

/// このコミットがリポジトリの辞書を変えるか（ステージしたバージョンが HEAD と違う。最初のコミットでは、ステージしていれば）
fn changes_dictionary(top: &Path) -> Result<bool, Failure> {
    let changed = git(
        Some(top),
        &[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--",
            &format!(":(top,literal){REPO_DICTIONARY}"),
        ],
    )?;
    Ok(!changed.is_empty())
}

/// ステージした .textlintignore に当たる、インデックスのファイルのパス
fn ignored(top: &Path) -> Result<HashSet<String>, Failure> {
    // 普通のファイルの .textlintignore だけを読む
    if !staged_mode(top, ".textlintignore")?.is_some_and(|mode| is_regular(&mode)) {
        return Ok(HashSet::new());
    }
    let patterns = git(Some(top), &["show", ":.textlintignore"])?;
    // --exclude-from はファイルを読むので、git dir の中（ほかのユーザーが先に置けない）に、無い名前で作って書く
    let (path, mut file) = private_file(top)?;
    let written = file.write_all(&patterns);
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(Failure(format!("{} に書けない: {e}", path.display())));
    }
    // パスはバイトのまま渡す（UTF-8 でない名前のディレクトリの下でも同じファイルを指す）
    let mut exclude = OsString::from("--exclude-from=");
    exclude.push(&path);
    let args: [&OsStr; 5] = [
        "ls-files".as_ref(),
        "-z".as_ref(),
        "--cached".as_ref(),
        "--ignored".as_ref(),
        &exclude,
    ];
    let listed = git(Some(top), &args);
    let _ = std::fs::remove_file(&path);
    Ok(listed?
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect())
}

/// git dir の中に、まだ無い名前の空のファイルを作って開く（既にある名前の symlink を辿って書かない）
fn private_file(top: &Path) -> Result<(PathBuf, File), Failure> {
    let dir = git(Some(top), &["rev-parse", "--absolute-git-dir"])?;
    let dir = path_from_git(dir);
    for n in 0.. {
        let path = dir.join(format!(
            "ja-terms-textlintignore-{}-{n}",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Failure(format!("{} を作れない: {e}", path.display()))),
        }
    }
    unreachable!("名前の数は尽きない")
}

/// given は渡された辞書。無ければステージしたリポジトリの辞書に共通の辞書を重ねる
pub(crate) fn run(given: Option<Dictionary>) -> Result<u8, Failure> {
    // git diff --cached --raw は直下からのパスを出すが、pathspec と git ls-files は今のディレクトリから読むので、
    // どの git も直下で実行する
    let top = git(None, &["rev-parse", "--show-toplevel"])?;
    let top = path_from_git(top);
    // 辞書は、検査するファイルが無くても読む（壊れた辞書をステージしたコミットを止める）
    let dictionary = match given {
        Some(given) => given,
        None => {
            let (dictionary, replaced) = staged_dictionary(&top)?;
            if !replaced.is_empty() && changes_dictionary(&top)? {
                print(&format!(
                    "⚠️  ステージした {REPO_DICTIONARY} が、共通の辞書の規則を、同じ expected で pattern の違う規則で除外します。置き換えるつもりが無ければ、除外される共通の規則もリポジトリの辞書にコピーしてください（ja-terms overrides で一覧を出す）\n{}\n",
                    replaced.join("\n")
                ))?;
            }
            dictionary
        }
    };
    let dictionary = &dictionary;
    let files = staged_files(&top)?;
    if files.is_empty() {
        return Ok(0);
    }
    let ignored = ignored(&top)?;
    let files: Vec<_> = files
        .into_iter()
        .filter(|(path, _)| !ignored.contains(path))
        .collect();
    if files.is_empty() {
        return Ok(0);
    }
    let mut out = String::from("🔍 Checking Japanese terms...\n");
    let mut total = 0;
    let mut failure = None;
    for (path, blob) in &files {
        // pathspec が拡張子で選んでいる
        let syntax = report::syntax_of(path).expect("pathspec の拡張子");
        // 読めないブロブも、それまでの報告を出してから検査できなかったとする
        let checked = git(Some(&top), &["cat-file", "blob", blob]).and_then(|blob| {
            let text = String::from_utf8_lossy(&blob).into_owned();
            report::check(dictionary, &text, syntax).map_err(|e| Failure(e.to_string()))
        });
        match checked {
            Ok(reports) => {
                for r in &reports {
                    out.push_str(&format!(
                        "{path}:{}:{}: {} [Error/prh]\n",
                        r.line, r.column, r.message
                    ));
                }
                total += reports.len();
            }
            Err(Failure(why)) => {
                failure = Some(format!("{path}: {why}"));
                break;
            }
        }
    }
    if let Some(why) = failure {
        out.push_str(&format!("❌ 語の検査が失敗しました（{why}）\n"));
        print(&out)?;
        return Ok(2);
    }
    if total == 0 {
        print(&out)?;
        return Ok(0);
    }
    let plural = if total == 1 { "" } else { "s" };
    out.push_str(&format!("\n{total} problem{plural}\n"));
    out.push_str(
        "❌ 崩れた日本語の語があります。上の「誤り => 正しい語」に直してください（辞書: claude-harness の crates/ja-terms/prh.yml と、あればリポジトリの .ja-terms/prh.yml）\n",
    );
    print(&out)?;
    Ok(1)
}
