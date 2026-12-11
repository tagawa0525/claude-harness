//! `claude-hooks script kept-sentences --old <元のバージョン>... --new <今のバージョン>...` /
//! `claude-hooks script kept-sentences --base <base> <パス>...`: 規則の文書を縮めたとき、今のバージョンの文のうち
//! 元のバージョンに無いものを出す（ADR-0088。`~/.claude/scripts/kept-sentences.sh` が呼ぶ）。
//!
//! `--base` は、各パスの `<base>` のバージョン（`git show <base>:./<相対のパス>` を、
//! ファイルに最も近い在るディレクトリで引く。絶対パスは cwd によらずファイルのあるリポジトリで引く）
//! を元のバージョンに、作業ツリーのファイルを今のバージョンにする。`<base>` に無いパス（文を移した先の新しいファイル）
//! は今のバージョンだけ、作業ツリーに無いパス（文を移した元の消したファイル）は元のバージョンだけに数え、
//! どちらにも無いパスは誤り。一時のファイルに書き出させないのは、プロセス置換 `<(…)` の `/dev/fd/N` を
//! Windows のネイティブの exe が開けない見込みのため。
//!
//! 規則の文書を縮めるときは、文を消すか、ほかの記載先を指す形に替えるだけにし、残す文の字句を変えない
//! （言い換えると、どの項や量に掛かるか（主語、否定、条件）がずれ、レビューのラウンドごとに食い違いが出る）。
//! 文書を塊（段落、箇条書きの項、見出し、表の行、コードブロックの行）に分け、塊を文に切って、今のバージョンの
//! 文ごとに、元のバージョンに同じ文があるかを見る。部分文字列でなく文の全体で比べるのは、文の頭の条件や、「。」で
//! 終わらない項目の後ろの限定を落とした文も、元の文の部分文字列になるため。文は括弧と鉤括弧の外の「。」
//! 「？」「！」と塊の終わりで切る（括弧の中で切ると、切った部分がどれも元のバージョンにあれば、その間を消しても
//! 見つからない）。比べる前に、箇条書きの印、見出しの #、引用の > を除き、空白（行の折り返しと字下げを含む）は
//! 英数字の間だけ 1 つに縮めて残し（コマンドの中の空白の違いは見つける）、日本語の文字に接する空白を除き、
//! 文の終わりの「。」を 1 つ除く（地の文の 1 文を箇条書きの項目にしたときの「。」の有無は数えない）。
//!
//! 出力（元に無い文ごと）: `CHANGED: <今のバージョンのファイル>:<文の始まる行>: <文>`。指す先を替えた文も出るので、
//! 出た文ごとに、指す形に替えたものか、元の文に戻すかを決める。
//!
//! 終了コード: 0 どの文も元のバージョンにある / 1 元に無い文がある / 2 使い方の誤り、ファイルが読めない

use crate::git::git;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

// `S` は Python の正規表現の `\s`（str.isspace の文字）。Rust の `\s`（Unicode の White_Space）は \x1c〜\x1f を含まない
static LIST_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^{S}*(?:[-*+]|\d+\.){S}+")).unwrap());
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^{S}*#{{1,6}}{S}+")).unwrap());
static QUOTE_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{S}*>{S}?")).unwrap());
static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{S}*(```|~~~)")).unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"{S}+")).unwrap());
const S: &str = r"[\s\x1c-\x1f]";
const SENTENCE_END: &str = "。？！";
const OPEN: &str = "（(「『";
const CLOSE: &str = "）)」』";

const USAGE: &str = "Usage: kept-sentences.sh --old <元のバージョン>... --new <今のバージョン>... | --base <base> <パス>...";

/// 比べるバージョンの並び（元のバージョンの内容、(今のバージョンのパス, 内容)）
type Versions = (Vec<String>, Vec<(String, String)>);

pub fn main(args: &[String]) -> i32 {
    let versions = match parse_base(args) {
        Some(Ok((base, paths))) => from_base(&base, &paths),
        Some(Err(())) => None,
        None => match parse_args(args) {
            Some((olds, news)) => from_files(&olds, &news),
            None => {
                eprintln!("{USAGE}");
                None
            }
        },
    };
    let Some((olds, news)) = versions else {
        return 2;
    };
    // 塊ごとに切るので、別の段落の文をつないだ文は元のバージョンのどの文とも一致しない
    let mut old = HashSet::new();
    for text in &olds {
        for block in blocks(text) {
            old.extend(sentences(&block).into_iter().map(|(_, s)| key(&s)));
        }
    }
    let mut changed = false;
    for (path, text) in &news {
        for block in blocks(text) {
            for (line, sentence) in sentences(&block) {
                let k = key(&sentence);
                if !k.is_empty() && !old.contains(&k) {
                    println!("CHANGED: {path}:{line}: {sentence}");
                    changed = true;
                }
            }
        }
    }
    i32::from(changed)
}

fn from_files(olds: &[String], news: &[String]) -> Option<Versions> {
    let olds = olds.iter().map(|p| read(p)).collect::<Option<Vec<_>>>()?;
    let news = news
        .iter()
        .map(|p| read(p).map(|t| (p.clone(), t)))
        .collect::<Option<Vec<_>>>()?;
    Some((olds, news))
}

/// `--base <base> <パス>...` の形なら Some。形が誤っていれば（パスが無い、ほかのオプションとの併用）Some(Err)
fn parse_base(args: &[String]) -> Option<Result<(String, Vec<String>), ()>> {
    let first = args.first()?;
    let (name, value) = match first.split_once('=') {
        Some((name, value)) => (name, Some(value.to_string())),
        None => (first.as_str(), None),
    };
    if !(name.len() > 2 && "--base".starts_with(name)) {
        return None;
    }
    let mut rest = args[1..].iter();
    let Some(base) = value.or_else(|| rest.next().cloned()) else {
        eprintln!("{USAGE}");
        return Some(Err(()));
    };
    let paths: Vec<String> = rest.cloned().collect();
    if base.is_empty() || paths.is_empty() || paths.iter().any(|p| p.starts_with('-')) {
        eprintln!("{USAGE}");
        return Some(Err(()));
    }
    Some(Ok((base, paths)))
}

/// 各パスの base のバージョンと作業ツリーのバージョン
fn from_base(base: &str, paths: &[String]) -> Option<Versions> {
    let mut olds = Vec::new();
    let mut news = Vec::new();
    for path in paths {
        let p = Path::new(path);
        if p.file_name().is_none() {
            eprintln!("ERROR: ファイルのパスではない: {path}");
            return None;
        }
        // git はファイルに最も近い在るディレクトリで呼ぶ（文を移した元のディレクトリごと消したときも引ける）
        let mut dir = p.parent().unwrap_or(Path::new(""));
        while !dir.as_os_str().is_empty() && !dir.is_dir() {
            dir = dir.parent().unwrap_or(Path::new(""));
        }
        let Some(name) = p
            .strip_prefix(dir)
            .ok()
            .and_then(|r| r.to_str())
            .map(|r| r.replace('\\', "/"))
        else {
            eprintln!("ERROR: ファイルのパスではない: {path}");
            return None;
        };
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if git(
            dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{base}^{{commit}}"),
            ],
        )
        .is_none()
        {
            eprintln!(
                "ERROR: {base} を {} のリポジトリで解けない（ディレクトリが無いか、git のリポジトリでないか、ref が無い）: {path}",
                dir.display()
            );
            return None;
        }
        let spec = format!("{base}:./{name}");
        // ファイル（blob）だけを元のバージョンにする。ディレクトリ（tree）を渡すと、
        // git show の木の一覧を文として読んでしまう
        let kind = git(dir, &["cat-file", "-t", &spec]);
        let at_base = kind.is_some();
        if let Some(kind) = kind.filter(|k| k != "blob") {
            eprintln!("ERROR: ファイルのパスではない（{base} では {kind}）: {path}");
            return None;
        }
        if at_base {
            let text = crate::git::run(dir, &["show", &spec], None)
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8(out.stdout));
            let Some(Ok(text)) = text else {
                eprintln!(
                    "ERROR: 読めない（UTF-8 でないか git が失敗した）: {spec}（{}）",
                    dir.display()
                );
                return None;
            };
            olds.push(text.replace("\r\n", "\n").replace('\r', "\n"));
        }
        if p.is_file() {
            news.push((path.clone(), read(path)?));
        } else if !at_base {
            eprintln!("ERROR: {base} にも作業ツリーにも無い: {path}");
            return None;
        }
    }
    Some((olds, news))
}

/// `--old` と `--new` の後に、次のオプションまでのファイルを 1 つ以上ずつ受ける。Python の argparse（`nargs="+"`）と
/// 同じく、`--old=FILE` と一意な省略形（`--o`、`--ne` など）を受け、同じオプションを重ねると後のものだけを残す
fn parse_args(args: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    let mut olds: Option<Vec<String>> = None;
    let mut news: Option<Vec<String>> = None;
    // 今ファイルを受けているオプション（true は --old）
    let mut current: Option<bool> = None;
    for arg in args {
        if arg.starts_with('-') && arg.len() > 1 {
            if let Some(is_old) = current {
                let open = if is_old { &olds } else { &news };
                if open.as_ref().is_some_and(Vec::is_empty) {
                    return None;
                }
            }
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), None),
            };
            let is_old = match name {
                _ if name.len() > 2 && "--old".starts_with(name) => true,
                _ if name.len() > 2 && "--new".starts_with(name) => false,
                _ => return None,
            };
            let slot = if is_old { &mut olds } else { &mut news };
            *slot = Some(value.map(|v| vec![v.to_string()]).unwrap_or_default());
            current = Some(is_old);
            continue;
        }
        let slot = match current? {
            true => &mut olds,
            false => &mut news,
        };
        slot.as_mut()?.push(arg.clone());
    }
    let (olds, news) = (olds?, news?);
    (!olds.is_empty() && !news.is_empty()).then_some((olds, news))
}

/// ファイルの内容。CRLF と CR を LF に読み替える（CR だけの改行も行の区切りに数える）
fn read(path: &str) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text.replace("\r\n", "\n").replace('\r', "\n")),
        Err(e) => {
            eprintln!("ERROR: 読めない: {path}: {e}");
            None
        }
    }
}

/// Python の str.isspace（`str.strip` が取り除く文字）。Unicode の White_Space に \x1c〜\x1f を追加したもの
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// 塊ごとに、(行番号, 印を除いた行) の並び
fn blocks(text: &str) -> Vec<Vec<(usize, String)>> {
    let mut out = Vec::new();
    let mut cur: Vec<(usize, String)> = Vec::new();
    let mut fence: Option<String> = None;
    for (index, raw) in text.split('\n').enumerate() {
        let no = index + 1;
        if let Some(open) = &fence {
            if FENCE.is_match(raw) && strip(raw).starts_with(open.as_str()) {
                fence = None;
            } else {
                out.push(vec![(no, raw.to_string())]);
            }
            continue;
        }
        if let Some(m) = FENCE.captures(raw) {
            flush(&mut out, &mut cur);
            fence = Some(m[1].to_string());
            continue;
        }
        if strip(raw).is_empty() {
            flush(&mut out, &mut cur);
            continue;
        }
        if HEADING.is_match(raw) || raw.trim_start_matches(is_py_space).starts_with('|') {
            flush(&mut out, &mut cur);
            out.push(vec![(no, HEADING.replace(raw, "").into_owned())]);
            continue;
        }
        let mut line = QUOTE_MARK.replace(raw, "").into_owned();
        if LIST_MARK.is_match(&line) {
            flush(&mut out, &mut cur);
            line = LIST_MARK.replace(&line, "").into_owned();
        }
        cur.push((no, line));
    }
    flush(&mut out, &mut cur);
    out
}

fn flush(out: &mut Vec<Vec<(usize, String)>>, cur: &mut Vec<(usize, String)>) {
    if !cur.is_empty() {
        out.push(std::mem::take(cur));
    }
}

/// 塊を括弧の外の文の終わりで切った、(文の始まる行番号, 文) の並び
fn sentences(block: &[(usize, String)]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut buf = String::new();
    let mut depth: usize = 0;
    for (no, line) in block {
        for ch in strip(line).chars() {
            start.get_or_insert(*no);
            buf.push(ch);
            if OPEN.contains(ch) {
                depth += 1;
            } else if CLOSE.contains(ch) {
                // 対になっていない閉じ括弧（「1)」など）で深さを負にしない
                depth = depth.saturating_sub(1);
            } else if SENTENCE_END.contains(ch) && depth == 0 {
                out.push((start.take().unwrap_or(*no), std::mem::take(&mut buf)));
            }
        }
        if buf.chars().last().is_some_and(|c| c.is_ascii()) {
            buf.push(' ');
        }
    }
    if !strip(&buf).is_empty() {
        out.push((start.unwrap_or_default(), buf));
    }
    out.into_iter()
        .map(|(no, s)| (no, strip(&s).to_string()))
        .collect()
}

/// 比べる形: 空白を 1 つに縮め、日本語の文字に接する空白を除き、文の終わりの「。」を 1 つ除く
fn key(sentence: &str) -> String {
    let collapsed = SPACES.replace_all(sentence, " ");
    let s: Vec<char> = strip(&collapsed).chars().collect();
    // 日本語の文字に接する空白は、行の折り返しの位置で有無が変わるので数えない
    let kept: String = s
        .iter()
        .enumerate()
        .filter(|&(i, &c)| {
            c != ' '
                || !(s.get(i + 1).is_some_and(|n| !n.is_ascii())
                    || i.checked_sub(1).is_some_and(|p| !s[p].is_ascii()))
        })
        .map(|(_, c)| *c)
        .collect();
    kept.strip_suffix('。').map(str::to_string).unwrap_or(kept)
}
