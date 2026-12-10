//! ADR の検査。ADR のパスと内容の組を受け取り、違反（error）と注意（warning）をすべて返す。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::parse::{FrontMatter, Value, adr_refs, markdown_lines, parse_front_matter};
use crate::{
    ADR_DIR, AMENDABLE_KEYS, DECIDED_CONTEXT_SECTIONS, DECISION_SECTION, KEYS, Kind, OPTIONAL_KEYS,
    RECOMMENDED_SECTIONS, REQUIRED_SECTIONS, STATUSES, Section, is_adr_path, is_renumber_subject,
    recommended_sections, record_name, record_number,
};

/// 違反か注意か。違反があればコミットを止める。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
}

/// 検査で見つかったもの。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// リポジトリの直下からのパス（`/` 区切り）。
    pub path: String,
    /// 行番号（1 から）。ファイル全体についてなら `None`。
    pub line: Option<usize>,
    pub severity: Severity,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        match self.line {
            Some(line) => write!(f, "{}:{line}: {severity}: {}", self.path, self.message),
            None => write!(f, "{}: {severity}: {}", self.path, self.message),
        }
    }
}

/// `adrs`（docs/adr の直下の .md のパスと内容）の形と、ADR どうしの参照を確かめる。`issues` は docs/issues の
/// issue の番号で、`None`（docs/issues の無いリポジトリ）なら `issues` の要素は形だけを見る。`scanned` は置き換え
/// られた ADR への参照を探すファイル（docs/adr の中のものは見ない）。
pub fn check(
    adrs: &BTreeMap<String, String>,
    issues: Option<&BTreeSet<u32>>,
    scanned: &BTreeMap<String, String>,
) -> Vec<Finding> {
    let mut out = Found::default();
    let docs = parse_adrs(adrs, &mut out);
    let existing: BTreeSet<u32> = docs.iter().map(|d| d.number).collect();
    check_unique(&docs, &mut out);
    for doc in &docs {
        check_front(doc, &mut out);
        check_heading(doc, &mut out);
        check_sections(doc, &mut out);
        check_issues(doc, issues, &mut out);
    }
    check_supersession(&docs, &existing, &mut out);
    check_amendments(&docs, &mut out);
    check_mentions(&docs, scanned, &mut out);
    let mut found = out.0;
    found.sort();
    found
}

/// 置き換えの関係が効く status（決定が一度は効力を持った）。決める前（proposed、deferred）と、効力を持たずに
/// 終わった（rejected、withdrawn）ADR の `supersedes` は、古い ADR をまだ置き換えていない。
/// 一部の置き換え（`amends` と `amended-by`）でも、置き換える側と置き換えられる側の status をこれで判定する。
const TOOK_EFFECT: [&str; 3] = ["accepted", "superseded", "deprecated"];

/// 集めている違反と注意。
#[derive(Default)]
struct Found(Vec<Finding>);

impl Found {
    fn push(
        &mut self,
        severity: Severity,
        path: &str,
        line: Option<usize>,
        message: impl ToString,
    ) {
        self.0.push(Finding {
            path: path.to_string(),
            line,
            severity,
            message: message.to_string(),
        });
    }

    fn error(&mut self, path: &str, line: Option<usize>, message: impl ToString) {
        self.push(Severity::Error, path, line, message);
    }

    fn warning(&mut self, path: &str, line: Option<usize>, message: impl ToString) {
        self.push(Severity::Warning, path, line, message);
    }
}

/// 1 件の ADR。
struct Adr<'a> {
    path: &'a str,
    number: u32,
    front: FrontMatter,
    /// コードブロックの外の行（フロントマターを含む）。コードブロックが閉じていなければ `None` で、行を見る検査を飛ばす。
    lines: Option<Vec<(usize, &'a str)>>,
}

impl Adr<'_> {
    /// 1 つの文字列の `status`。ないか一覧なら空。
    fn status(&self) -> &str {
        match self.front.get("status") {
            Some(Value::Scalar(s)) => s,
            _ => "",
        }
    }

    fn items(&self, key: &str) -> Vec<&str> {
        self.front.get(key).map(Value::items).unwrap_or_default()
    }

    /// `key` の要素のうち、`ADR-NNNN` の形のものの番号。
    fn adr_items(&self, key: &str) -> BTreeSet<u32> {
        self.items(key).into_iter().filter_map(single_adr).collect()
    }
}

/// docs/adr の直下の、番号で始まる .md（[`is_adr_path`]）を読む。名前とフロントマターが読めないものは違反にして除く。
fn parse_adrs<'a>(adrs: &'a BTreeMap<String, String>, out: &mut Found) -> Vec<Adr<'a>> {
    let mut docs = Vec::new();
    for (path, text) in adrs {
        let Some(name) = path
            .strip_prefix(ADR_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            continue;
        };
        if !is_adr_path(path) {
            continue;
        }
        let Some(number) = record_number(name) else {
            out.error(path, None, "file name is not NNNN-kebab-case.md");
            continue;
        };
        let front = match parse_front_matter(text) {
            Ok(front) => front,
            Err(e) => {
                out.error(path, None, e);
                continue;
            }
        };
        let lines = match markdown_lines(text) {
            Ok(lines) => Some(lines),
            Err(e) => {
                out.error(path, None, e);
                None
            }
        };
        docs.push(Adr {
            path,
            number,
            front,
            lines,
        });
    }
    docs
}

/// 番号の重複。
fn check_unique(docs: &[Adr], out: &mut Found) {
    unique(Kind::Adr, docs.iter().map(|d| (d.path, d.number)), out);
}

/// `numbered`（パスと番号）の番号の重複。振り直しのコマンドを添える（renumber は、このブランチで追加した側を自分で
/// 選んで振り直し、コミットまで行う。どちらが追加した側かは check からは決めないので、番号だけを渡す形にする）
fn unique<'a>(kind: Kind, numbered: impl Iterator<Item = (&'a str, u32)>, out: &mut Found) {
    let mut by_number: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for (path, number) in numbered {
        by_number.entry(number).or_default().push(path);
    }
    let kind_arg = match kind {
        Kind::Adr => "",
        Kind::Issue => "--kind issue ",
    };
    for (number, paths) in by_number {
        if let [first, rest @ ..] = paths.as_slice()
            && !rest.is_empty()
        {
            out.error(
                first,
                None,
                format!(
                    "number {number:04} is also used by {}; renumber the record this branch added with \
                     `design-records renumber {kind_arg}{number:04}` (it commits), then check with `git show` \
                     that the moved references point to the renumbered record",
                    rest.join(", ")
                ),
            );
        }
    }
}

/// docs/issues の issue（`paths`）の番号の重複。フロントマターと節の形は見ない（各リポジトリの検査に任せる。ADR-0018）。
pub fn check_issue_numbers(paths: &[String]) -> Vec<Finding> {
    let mut out = Found::default();
    unique(
        Kind::Issue,
        paths
            .iter()
            // 番号を振るときと同じく、3 桁で振った issue も数える
            .filter_map(|p| Some((p.as_str(), record_name(Kind::Issue, p)?.0))),
        &mut out,
    );
    out.0
}

/// docs/issues の issue のフロントマターの `status`。
pub const ISSUE_STATUSES: [&str; 2] = ["open", "closed"];

/// 閉じた issue の `resolution`。
pub const ISSUE_RESOLUTIONS: [&str; 7] = [
    "done",
    "wontfix",
    "by-design",
    "external",
    "cannot-reproduce",
    "duplicate",
    "obsolete",
];

/// 閉じた issue の `resolution` の読み方。決まった語（理由を添えてもよい）か、根拠（決めた ADR か解決したコミット）を
/// 書く形（xlc の docs/issues の形）。どちらも閉じた理由を機械で辿れるので通す（ADR-0099）。`resolution` を読むほかの
/// コード（/handoff の resume-state）もこれで読み、形の解釈を 1 か所に置く。
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution<'a> {
    /// [`ISSUE_RESOLUTIONS`] の語。`<語>: <理由>` の理由は読まない
    Word(&'a str),
    /// `ADR-NNNN`
    Adr(u32),
    /// `コミット <hash>`（7〜40 桁の英小文字の16進）。hash は rebase で変わるので探さない
    Commit,
}

impl<'a> Resolution<'a> {
    /// どの形でもなければ `None`。
    pub fn parse(value: &'a str) -> Option<Self> {
        if let Some(hash) = value.strip_prefix("コミット ") {
            let hex = hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            return ((7..=40).contains(&hash.len()) && hex).then_some(Resolution::Commit);
        }
        if let Some(n) = single_adr(value) {
            return Some(Resolution::Adr(n));
        }
        let word = match value.split_once(':') {
            Some((word, reason)) if !reason.trim().is_empty() => word,
            Some(_) => return None,
            None => value,
        };
        ISSUE_RESOLUTIONS
            .contains(&word)
            .then_some(Resolution::Word(word))
    }
}

/// issue の必須の節（`## ` の見出し）。
pub const ISSUE_SECTIONS: [&str; 2] = ["問題", CHECKLIST_SECTION];

/// チェックボックスの一覧を求める節。
const CHECKLIST_SECTION: &str = "完了の条件";

/// `issues`（docs/issues のパスと内容）のうち、フロントマターを持つものの形（`status`、閉じたときの `resolution`、
/// 必須の節）。フロントマターを持たない issue は、別の形で書くリポジトリのものとして見ない（ADR-0018）。形の違いは、
/// 既にある issue を止めないよう注意（warning）にする。
pub fn check_issue_format(issues: &BTreeMap<String, String>) -> Vec<Finding> {
    let mut out = Found::default();
    for (path, text) in issues {
        if !text.starts_with("---\n") {
            continue;
        }
        let front = match parse_front_matter(text) {
            Ok(front) => front,
            Err(e) => {
                out.warning(path, None, format!("front matter: {e}"));
                continue;
            }
        };
        for (line, key) in commented_keys(text) {
            out.warning(
                path,
                Some(line),
                format!(
                    "the value of `{key}` has `#` outside quotes, which YAML reads as a comment but \
                     design-records reads as part of the value; write only the value on the key line \
                     and quote issue numbers (\"#0012\")"
                ),
            );
        }
        let scalar = |key: &str| match front.get(key) {
            Some(Value::Scalar(s)) => Some(s.as_str()),
            _ => None,
        };
        match scalar("status") {
            Some(status) if ISSUE_STATUSES.contains(&status) => {
                if status == "closed" && scalar("resolution").and_then(Resolution::parse).is_none()
                {
                    out.warning(
                        path,
                        None,
                        format!(
                            "a closed issue needs `resolution`: one of {} (optionally followed by \
                             `: <reason>`), `ADR-NNNN` (the deciding ADR), or `コミット <hash>` \
                             (the resolving commit, 7 to 40 lowercase hex digits)",
                            ISSUE_RESOLUTIONS.join(" | ")
                        ),
                    );
                }
            }
            _ => out.warning(
                path,
                None,
                format!("`status` must be {}", ISSUE_STATUSES.join(" or ")),
            ),
        }
        let Ok(lines) = markdown_lines(text) else {
            continue;
        };
        for section in ISSUE_SECTIONS {
            let Some(start) = lines
                .iter()
                .position(|(_, l)| l.strip_prefix("## ").is_some_and(|h| h.trim() == section))
            else {
                out.warning(path, None, format!("no section `{section}`"));
                continue;
            };
            if section == CHECKLIST_SECTION {
                let has_item = lines[start + 1..]
                    .iter()
                    .take_while(|(_, l)| !l.starts_with("## "))
                    .any(|(_, l)| {
                        ["- [ ]", "- [x]", "- [X]"]
                            .iter()
                            .any(|mark| l.trim_start().starts_with(mark))
                    });
                if !has_item {
                    out.warning(
                        path,
                        None,
                        format!("section `{section}` has no checklist item (`- [ ]` or `- [x]`)"),
                    );
                }
            }
        }
    }
    out.0
}

/// 閉じるときにだけ書くキー（開いている issue には無い）。
const CLOSING_KEYS: [&str; 4] = ["resolution", "resolved-by", "duplicate-of", "closed"];

/// `issues`（docs/issues のパスと内容）のうち、フロントマターを持つものの関係: 開いている issue の閉じるときのキー、
/// duplicate の `duplicate-of`、`blocked-by` と `duplicate-of` の相手の存在、開いている相手に塞がれたまま閉じた issue、
/// ADR の名前の形の `resolved-by` と `ADR-NNNN` の `resolution` の相手（`adr_paths` は追跡している ADR のパス）。
/// `resolved-by` と `resolution` のコミットの hash は rebase で変わり、探すと正しい記録を誤って示すので見ない。形の違いと同じく注意にする。
pub fn check_issue_links(issues: &BTreeMap<String, String>, adr_paths: &[String]) -> Vec<Finding> {
    let fronts: BTreeMap<&str, FrontMatter> = issues
        .iter()
        .filter(|(_, text)| text.starts_with("---\n"))
        .filter_map(|(path, text)| Some((path.as_str(), parse_front_matter(text).ok()?)))
        .collect();
    let scalar = |front: &FrontMatter, key: &str| match front.get(key) {
        Some(Value::Scalar(s)) => Some(s.clone()),
        _ => None,
    };
    // 番号ごとの status（フロントマターの無い issue は None）
    let status: BTreeMap<u32, Option<String>> = issues
        .keys()
        .filter_map(|path| {
            let (number, _) = record_name(Kind::Issue, path)?;
            let front = fronts.get(path.as_str());
            Some((number, front.and_then(|f| scalar(f, "status"))))
        })
        .collect();
    let adr_numbers: BTreeSet<u32> = adr_paths
        .iter()
        .filter_map(|p| record_name(Kind::Adr, p).map(|(n, _)| n))
        .collect();
    let mut out = Found::default();
    for (path, front) in &fronts {
        let state = scalar(front, "status");
        let present = |key: &str| front.get(key).is_some_and(|v| !v.items().is_empty());
        if state.as_deref() == Some("open") {
            let written: Vec<String> = CLOSING_KEYS
                .iter()
                .filter(|k| present(k))
                .map(|k| format!("`{k}`"))
                .collect();
            if !written.is_empty() {
                out.warning(
                    path,
                    None,
                    format!(
                        "an open issue has {}; write them when closing it",
                        written.join(", ")
                    ),
                );
            }
        }
        let closed = state.as_deref() == Some("closed");
        let resolution = scalar(front, "resolution");
        let resolution = resolution.as_deref().and_then(Resolution::parse);
        if closed && resolution == Some(Resolution::Word("duplicate")) && !present("duplicate-of") {
            out.warning(path, None, "a duplicate issue needs `duplicate-of`");
        }
        // resolved-by の ADR と同じく、docs/adr にあるかを見る
        if let Some(Resolution::Adr(n)) = resolution
            && !adr_numbers.contains(&n)
        {
            out.warning(
                path,
                None,
                format!("`resolution` names ADR-{n:04}, which is not an ADR in docs/adr"),
            );
        }
        for key in ["blocked-by", "duplicate-of"] {
            for item in front.get(key).map(Value::items).unwrap_or_default() {
                let number = item
                    .strip_prefix('#')
                    .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|n| n.parse::<u32>().ok());
                match number.map(|n| status.get(&n)) {
                    None => out.warning(
                        path,
                        None,
                        format!("`{key}` item {item:?} is not #<number>"),
                    ),
                    Some(None) => out.warning(
                        path,
                        None,
                        format!("`{key}` names {item}, which does not exist in docs/issues"),
                    ),
                    Some(Some(other)) => {
                        if key == "blocked-by" && closed && other.as_deref() == Some("open") {
                            out.warning(
                                path,
                                None,
                                format!(
                                    "the issue is closed but `blocked-by` names {item}, which is \
                                     open; close it after the issues blocking it are closed"
                                ),
                            );
                        }
                    }
                }
            }
        }
        if let Some(by) = scalar(front, "resolved-by") {
            // ADR の番号（`ADR-0012` か `0012`）か、ADR のファイルの名前（`0012-slug`）なら探す
            let bare = (by.len() == 4 && by.bytes().all(|b| b.is_ascii_digit()))
                .then(|| by.parse::<u32>().ok())
                .flatten();
            let missing = match single_adr(&by).or(bare) {
                Some(n) => !adr_numbers.contains(&n),
                None => {
                    record_number(&format!("{by}.md")).is_some()
                        && !adr_paths.contains(&format!("{ADR_DIR}/{by}.md"))
                }
            };
            if missing {
                out.warning(
                    path,
                    None,
                    format!("`resolved-by` names {by}, which is not an ADR in docs/adr"),
                );
            }
        }
    }
    let mut found = out.0;
    found.sort();
    found
}

/// フロントマターの行のうち、引用符の外の値（一覧なら要素）の先頭か空白の後に `#` があるもの（YAML のコメント）の、
/// ファイルの行番号とキー。[`parse_front_matter`] は `#` を値として読む（引用符なしの `#0012` を消さないため）ので、
/// コメントのつもりの文が値に混ざり、ほかの YAML の読み手とは値が食い違う。引用符で囲んだ要素の中の `#` は値。
fn commented_keys(text: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    for (i, line) in text.lines().enumerate().skip(1) {
        if line == "---" {
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let items: Vec<&str> = match value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            Some(inner) => inner.split(',').map(str::trim).collect(),
            None => vec![value],
        };
        let commented = items.iter().any(|item| {
            !item.starts_with('"')
                && item
                    .char_indices()
                    // YAML のコメントの前に置けるのは空白とタブだけ（全角の空白の後の # は値）
                    .any(|(j, c)| c == '#' && (j == 0 || item[..j].ends_with([' ', '\t'])))
        });
        if commented {
            found.push((i + 1, key.trim()));
        }
    }
    found
}

/// `kind` の記録（`paths`）のうち、番号を予約したタグ（`reserved` は番号から slug へ）の slug と違う slug のもの
/// （ほかの記録が予約した番号を使っている）。`origin` は、リモート origin があるか（打ち直しのコマンドを選ぶ）。
pub fn check_reservations(
    kind: Kind,
    paths: &[String],
    reserved: &BTreeMap<u32, String>,
    origin: bool,
) -> Vec<Finding> {
    let mut out = Found::default();
    for path in paths {
        let Some((number, slug)) = record_name(kind, path) else {
            continue;
        };
        if let Some(owner) = reserved.get(&number).filter(|owner| *owner != slug) {
            let kind_option = match kind {
                Kind::Adr => String::new(),
                Kind::Issue => format!("--kind {} ", kind.name()),
            };
            let tag = kind.tag(number);
            let renumber = format!("run `design-records renumber {kind_option}{number}`");
            // タグの slug のファイルも同じ番号で並んでいれば、ほかの記録が番号を取った場合だけ（改名ではない）。
            // 並んでいなければ、どちらかは履歴を引かないと分からない（check は走査も通信もしない。ADR-0018）ので両方を示す
            let owner_present = paths
                .iter()
                .any(|p| record_name(kind, p) == Some((number, owner.as_str())));
            // origin へは打つ前のタグを期待値にした lease で送り、拒まれたら手元のタグを戻す（手元だけが打ち直されると
            // slug がファイルと合い、check が注意を出さなくなる）。採らなかった手順とサブコマンドにする案は #519
            let retag = format!("git tag -f -a {tag} -m {} '{tag}^{{}}'", shell_quote(slug));
            let retag = if origin {
                format!(
                    "old=$(git rev-parse refs/tags/{tag}) && {retag} && \
                     {{ git push --force-with-lease=refs/tags/{tag}:\"$old\" origin refs/tags/{tag} || \
                     {{ git update-ref refs/tags/{tag} \"$old\"; false; }}; }}"
                )
            } else {
                retag
            };
            let advice = if owner_present {
                renumber
            } else {
                format!(
                    "if another record took the number, {renumber}; if this record is the reserved \
                     one and its file name was renamed, run `{retag}`"
                )
            };
            out.warning(
                path,
                None,
                format!("number {number:04} is reserved for `{owner}` by tag {tag}; {advice}"),
            );
        }
    }
    out.0
}

/// シェルに貼る 1 語（単一引用符で囲む）。
fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// フロントマターの値の表示（違反の文に入れる）。
fn show(value: &Value) -> String {
    match value {
        Value::Empty => "empty".to_string(),
        Value::Scalar(s) => format!("{s:?}"),
        Value::List(items) => format!("{items:?}"),
    }
}

/// フロントマターのキー、`status` の値、日付。
fn check_front(doc: &Adr, out: &mut Found) {
    for key in KEYS {
        if doc.front.get(key).is_none() {
            out.error(doc.path, None, format!("front matter has no `{key}`"));
        }
    }
    for key in doc.front.keys() {
        if !KEYS.contains(&key) && !OPTIONAL_KEYS.contains(&key) {
            out.error(
                doc.path,
                None,
                format!("unexpected front matter key `{key}`"),
            );
        }
    }
    match doc.front.get("status") {
        Some(Value::Scalar(s)) if STATUSES.contains(&s.as_str()) => {}
        Some(value) => out.error(
            doc.path,
            None,
            format!(
                "`status` must be one of {}, not {}",
                STATUSES.join(", "),
                show(value)
            ),
        ),
        None => {}
    }
    match doc.front.get("date") {
        Some(Value::Scalar(s)) if is_date(s) => {}
        Some(value) => out.error(
            doc.path,
            None,
            format!("`date` is not YYYY-MM-DD: {}", show(value)),
        ),
        None => {}
    }
}

/// 暦にある日付の `YYYY-MM-DD` か（月の日数と閏年を見る）。
pub(crate) fn is_date(s: &str) -> bool {
    let bytes = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| bytes[r].iter().all(u8::is_ascii_digit);
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !digits(0..4)
        || !digits(5..7)
        || !digits(8..10)
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        s[0..4].parse::<u32>(),
        s[5..7].parse::<u32>(),
        s[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// 最初の見出しが `# ADR-NNNN: 題名` で、番号がファイルの番号と同じか。
fn check_heading(doc: &Adr, out: &mut Found) {
    let Some(lines) = &doc.lines else {
        return;
    };
    let prefix = format!("# ADR-{:04}: ", doc.number);
    let heading = lines.iter().find(|(_, l)| l.starts_with("# "));
    let ok = heading.is_some_and(|(_, l)| {
        l.strip_prefix(&prefix)
            .is_some_and(|t| !t.trim().is_empty())
    });
    if !ok {
        out.error(
            doc.path,
            heading.map(|(n, _)| *n),
            format!("first heading must be `{prefix}<title>`"),
        );
    }
}

/// 2 段目以下の見出しの文字列。
fn subheadings<'a>(lines: &[(usize, &'a str)]) -> BTreeSet<&'a str> {
    lines
        .iter()
        .filter_map(|(_, line)| {
            let rest = line.strip_prefix("##")?.trim_start_matches('#');
            rest.strip_prefix(' ').map(str::trim)
        })
        .collect()
}

/// 必須の節（無ければ違反）と推奨の節（無ければ注意）。日本語の見出しか、MADR の英語の原文で書く。
fn check_sections(doc: &Adr, out: &mut Found) {
    let Some(lines) = &doc.lines else {
        return;
    };
    let headings = subheadings(lines);
    let missing = |s: &Section| !headings.contains(s.ja) && !headings.contains(s.en);
    for section in REQUIRED_SECTIONS.iter().filter(|s| missing(s)) {
        out.error(
            doc.path,
            None,
            format!("no section `{}` (or `{}`)", section.ja, section.en),
        );
    }
    for section in recommended_sections(doc.status())
        .iter()
        .filter(|s| missing(s))
    {
        out.warning(
            doc.path,
            None,
            format!(
                "no section `{}` (or `{}`) (recommended)",
                section.ja, section.en
            ),
        );
    }
}

/// `ADR-NNNN` のちょうど 1 つの参照なら、その番号。
fn single_adr(item: &str) -> Option<u32> {
    match adr_refs(item).as_slice() {
        [n] if item == format!("ADR-{n:04}") => Some(*n),
        _ => None,
    }
}

/// `issues` の要素が `#<番号>` か。docs/issues のあるリポジトリでは、その番号の issue があるか。
fn check_issues(doc: &Adr, issues: Option<&BTreeSet<u32>>, out: &mut Found) {
    for item in doc.items("issues") {
        let number = item
            .strip_prefix('#')
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<u32>().ok());
        match (number, issues) {
            (None, _) => out.error(
                doc.path,
                None,
                format!("`issues` item {item:?} is not #<number>"),
            ),
            (Some(n), Some(known)) if !known.contains(&n) => out.error(
                doc.path,
                None,
                format!("`issues` names {item}, which does not exist in docs/issues"),
            ),
            _ => {}
        }
    }
}

/// `requires`、`supersedes`、`superseded-by`、`amends`、`amended-by` の参照先と、全体の置き換えの状態と両方向の一致
/// （一部の置き換えの一致は [`check_amendments`]）。
fn check_supersession(docs: &[Adr], existing: &BTreeSet<u32>, out: &mut Found) {
    for doc in docs {
        for key in [
            "requires",
            "supersedes",
            "superseded-by",
            "amends",
            "amended-by",
        ] {
            for item in doc.items(key) {
                match single_adr(item) {
                    Some(n) if existing.contains(&n) => {}
                    Some(_) => out.error(
                        doc.path,
                        None,
                        format!("`{key}` names {item}, which does not exist"),
                    ),
                    None => out.error(
                        doc.path,
                        None,
                        format!("`{key}` item {item:?} is not ADR-NNNN"),
                    ),
                }
            }
        }
        let superseded = doc.status() == "superseded";
        let by_set = !doc.items("superseded-by").is_empty();
        if superseded && !by_set {
            out.error(
                doc.path,
                None,
                "status is superseded but `superseded-by` is empty",
            );
        }
        if !superseded && by_set {
            out.error(
                doc.path,
                None,
                "`superseded-by` is set but status is not superseded",
            );
        }
    }
    // 番号が重なっていれば、最初の ADR で比べる（重なりは check_unique が示す）
    let mut by_number: BTreeMap<u32, &Adr> = BTreeMap::new();
    for doc in docs {
        by_number.entry(doc.number).or_insert(doc);
    }
    for (&new, doc) in &by_number {
        if !TOOK_EFFECT.contains(&doc.status()) {
            continue;
        }
        for old in doc.adr_items("supersedes") {
            if by_number
                .get(&old)
                .is_some_and(|o| !o.adr_items("superseded-by").contains(&new))
            {
                out.error(
                    doc.path,
                    None,
                    format!(
                        "supersedes ADR-{old:04}, but ADR-{old:04} is not superseded-by ADR-{new:04}"
                    ),
                );
            }
        }
    }
    for (&old, doc) in &by_number {
        for new in doc.adr_items("superseded-by") {
            let Some(successor) = by_number.get(&new) else {
                continue;
            };
            if !successor.adr_items("supersedes").contains(&old) {
                out.error(
                    doc.path,
                    None,
                    format!(
                        "superseded-by ADR-{new:04}, but ADR-{new:04} does not supersede ADR-{old:04}"
                    ),
                );
            } else if !TOOK_EFFECT.contains(&successor.status()) {
                // 置き換える側が効力を持つまで、古い ADR は採用中
                out.error(
                    doc.path,
                    None,
                    format!(
                        "superseded-by ADR-{new:04}, but ADR-{new:04} is {}",
                        successor.status()
                    ),
                );
            }
        }
    }
}

/// 一部の置き換え（`amends` と `amended-by`）の両方向の一致。置き換える側が効力を持つまで、古い ADR の決定は全体が
/// 効いているので、`amended-by` に挙げない。
fn check_amendments(docs: &[Adr], out: &mut Found) {
    // 番号が重なっていれば、最初の ADR で比べる（重なりは check_unique が示す）
    let mut by_number: BTreeMap<u32, &Adr> = BTreeMap::new();
    for doc in docs {
        by_number.entry(doc.number).or_insert(doc);
    }
    for (&n, doc) in &by_number {
        for key in ["amends", "amended-by"] {
            if doc.adr_items(key).contains(&n) {
                out.error(doc.path, None, format!("`{key}` names the ADR itself"));
            }
        }
        // 一部を置き換えられるのは、効いている（効いていた）決定だけ
        if !doc.items("amended-by").is_empty() && !TOOK_EFFECT.contains(&doc.status()) {
            out.error(
                doc.path,
                None,
                format!("`amended-by` is set but status is {}", doc.status()),
            );
        }
    }
    for (&new, doc) in &by_number {
        if !TOOK_EFFECT.contains(&doc.status()) {
            continue;
        }
        for old in doc.adr_items("amends").into_iter().filter(|&o| o != new) {
            let Some(amended) = by_number.get(&old) else {
                continue;
            };
            if !TOOK_EFFECT.contains(&amended.status()) {
                out.error(
                    doc.path,
                    None,
                    format!(
                        "amends ADR-{old:04}, but ADR-{old:04} is {}",
                        amended.status()
                    ),
                );
            } else if !amended.adr_items("amended-by").contains(&new) {
                out.error(
                    doc.path,
                    None,
                    format!("amends ADR-{old:04}, but ADR-{old:04} is not amended-by ADR-{new:04}"),
                );
            }
        }
    }
    for (&old, doc) in &by_number {
        for new in doc
            .adr_items("amended-by")
            .into_iter()
            .filter(|&n| n != old)
        {
            let Some(amender) = by_number.get(&new) else {
                continue;
            };
            if !amender.adr_items("amends").contains(&old) {
                out.error(
                    doc.path,
                    None,
                    format!(
                        "amended-by ADR-{new:04}, but ADR-{new:04} does not amend ADR-{old:04}"
                    ),
                );
            } else if !TOOK_EFFECT.contains(&amender.status()) {
                out.error(
                    doc.path,
                    None,
                    format!(
                        "amended-by ADR-{new:04}, but ADR-{new:04} is {}",
                        amender.status()
                    ),
                );
            }
        }
    }
}

/// 置き換えられた ADR への参照（docs/adr の外）。今の決定を指すよう、置き換えた ADR の番号を示す。
fn check_mentions(docs: &[Adr], scanned: &BTreeMap<String, String>, out: &mut Found) {
    let successors: BTreeMap<u32, Vec<String>> = docs
        .iter()
        .filter(|d| d.status() == "superseded")
        .map(|d| {
            let by = d.adr_items("superseded-by");
            (d.number, by.iter().map(|n| format!("ADR-{n:04}")).collect())
        })
        .filter(|(_, by): &(u32, Vec<String>)| !by.is_empty())
        .collect();
    if successors.is_empty() {
        return;
    }
    for (path, text) in scanned {
        if path.starts_with(&format!("{ADR_DIR}/")) {
            continue;
        }
        // Markdown のコードブロックは例なので見ない。閉じていないコードブロックの扱いはこの検査の外
        // （ADR でないファイルの形は問わない）なので、そのときはすべての行を見る
        let all = || text.lines().enumerate().map(|(i, l)| (i + 1, l)).collect();
        let lines: Vec<(usize, &str)> = if path.ends_with(".md") {
            markdown_lines(text).unwrap_or_else(|_| all())
        } else {
            all()
        };
        for (number, line) in lines {
            for n in adr_refs(line) {
                if let Some(by) = successors.get(&n) {
                    out.warning(
                        path,
                        Some(number),
                        format!("ADR-{n:04} is superseded by {}", by.join(", ")),
                    );
                }
            }
        }
    }
}

/// 置き換えた ADR を前提にしたままなら見直す status（効いているか、まだ決める前）。
const LIVE: [&str; 3] = ["accepted", "proposed", "deferred"];

/// `adrs` のうち ADR `path` を `requires` に持ち、status が [`LIVE`] の ADR の番号と、`path` を置き換えた ADR の番号
/// （`path` の `superseded-by` と、`supersedes` に `path` を挙げた ADR。片方だけのときの食い違いは [`check`] の違反）。
/// 置き換えた ADR は古い ADR を前提に書いた新しい決定なので、見直す相手から除く。読めないフロントマターの ADR は
/// 飛ばす（形の違反は [`check`] が示す）。
pub fn superseded_dependents(adrs: &BTreeMap<String, String>, path: &str) -> (Vec<u32>, Vec<u32>) {
    let front = |text: &str| parse_front_matter(text).ok();
    let adr_items = |front: &FrontMatter, key: &str| -> BTreeSet<u32> {
        front
            .get(key)
            .map(|v| v.items().into_iter().filter_map(single_adr).collect())
            .unwrap_or_default()
    };
    let number = |p: &str| {
        p.strip_prefix(ADR_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(record_number)
    };
    let (Some(old), Some(mut successors)) = (
        number(path),
        adrs.get(path)
            .and_then(|t| front(t))
            .map(|f| adr_items(&f, "superseded-by")),
    ) else {
        return (Vec::new(), Vec::new());
    };
    let others: Vec<(u32, FrontMatter)> = adrs
        .iter()
        .filter(|(p, _)| is_adr_path(p))
        .filter_map(|(p, text)| Some((number(p)?, front(text)?)))
        .collect();
    successors.extend(
        others
            .iter()
            .filter(|(_, f)| adr_items(f, "supersedes").contains(&old))
            .map(|(n, _)| *n),
    );
    let dependents = others
        .iter()
        .filter(|(n, f)| {
            *n != old
                && !successors.contains(n)
                && matches!(f.get("status"), Some(Value::Scalar(s)) if LIVE.contains(&s.as_str()))
                && adr_items(f, "requires").contains(&old)
        })
        .map(|(n, _)| *n)
        .collect();
    (dependents, successors.into_iter().collect())
}

/// 決めた時点の記録（フロントマターの直せないキー、表題、必須の 3 節、決定の要因、各案の長所と短所）が変わったか（確定した ADR に許す変更を除いて比べる）。
pub fn body_changed(old: &str, new: &str) -> bool {
    body(old) != body(new)
}

/// `new` の `amends` にあって `old`（分岐点のバージョン。分岐点に無い ADR は `None`）に無い ADR の番号。
/// 読めないフロントマターは結びが無いものとして読む（形の違反は [`check`] が示す）。`amended-by` は見ない:
/// 結びを始めるのは `amends` の側で、`amends` の無い `amended-by` は [`check`] が違反にする。分岐点で決める前の
/// status だった ADR の `amends` を確定したときは、相手に `amended-by` を追加する必要があり、
/// それを止めると確定できなくなる。
pub fn added_amends(old: Option<&str>, new: &str) -> Vec<u32> {
    let amends = |text: &str| -> BTreeSet<u32> {
        parse_front_matter(text)
            .ok()
            .and_then(|f| {
                f.get("amends")
                    .map(|v| v.items().into_iter().filter_map(single_adr).collect())
            })
            .unwrap_or_default()
    };
    let before = old.map(amends).unwrap_or_default();
    amends(new)
        .into_iter()
        .filter(|n| !before.contains(n))
        .collect()
}

/// 「## 変更」の節の項（`- ` で始まる行）。決定の一部の変更を 1 項ずつ追記する（ADR-0067）。
fn change_items(text: &str) -> BTreeSet<&str> {
    section_lines(text, &["変更"])
        .into_iter()
        .filter(|l| l.starts_with("- "))
        .collect()
}

/// 2 段目の節 `titles` のどれかの行。見出しはコードブロックの外で探し、決定と理由の下の帰結と確認は含めない
/// （今の事実を書く節）。
fn section_lines<'a>(text: &'a str, titles: &[&str]) -> Vec<&'a str> {
    let Ok(outside) = markdown_lines(text) else {
        return Vec::new();
    };
    let mut inside = false;
    let mut facts = false;
    let mut out = Vec::new();
    for (_, line) in outside {
        let title = line.trim_start_matches('#').trim();
        if line.starts_with("# ") || line.starts_with("## ") {
            inside = line.starts_with("## ") && titles.contains(&title);
            facts = false;
        } else if line.starts_with("### ") {
            facts = RECOMMENDED_SECTIONS
                .iter()
                .any(|s| title == s.ja || title == s.en);
        } else if inside && !facts {
            out.push(line);
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

/// 「確認」の節（2 段目でも、決定と理由の下の 3 段目でも）の、バッククォートで囲んだ語のうち、ファイルのパスの形
/// （空白を含まず、`/` を含むか拡張子を持つ）のもの。実在は見ない（呼び出し側が調べる）。節の見出しはコードブロックの外で探す。
pub fn confirmation_paths(text: &str) -> Vec<String> {
    let Ok(outside) = markdown_lines(text) else {
        return Vec::new();
    };
    let mut level = 0;
    let mut paths = Vec::new();
    for (_, line) in outside {
        let hashes = line.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            let title = line[hashes..].trim();
            level = if CONFIRMATION_TITLES.contains(&title) {
                hashes
            } else if hashes <= level {
                0
            } else {
                level
            };
        } else if level > 0 {
            // 偶数番目の `` ` `` で区切った断片がコードスパン
            for span in line.split('`').skip(1).step_by(2) {
                if is_path_like(span) && !paths.iter().any(|p| p == span) {
                    paths.push(span.to_string());
                }
            }
        }
    }
    paths
}

const CONFIRMATION_TITLES: [&str; 2] = ["確認", "Confirmation"];

/// ADR `adr`（`tip` でのパス。内容は `text`）の「確認」の節に挙げたファイルのうち、`range` で ADR を最後に見直した
/// コミットより後に、`tip` までに変わったもの（挙げた順）。実装を直したのに ADR が前のバージョンのままになる
/// 食い違いを示す（#53）。design-records check と git-merge-state が同じ判定を使う。
///
/// - `git` は git を引数で実行し、標準出力を返す。`log.showSignature` は切る（署名の検証の行が hash の行に混ざる）
/// - renumber のコミット（[`is_renumber_subject`]）は、見直しとしても実装の変更としても数えない。
///   改名の前のバージョンも辿る
/// - `excluded`（既定ブランチ）から入った変更は、このブランチが実装を直したのではないので数えない
/// - ADR と、`tip` のファイル（blob。`is_file`）でないもの（ディレクトリ、サブモジュール、コマンド、外のパス）は見ない
pub fn stale_confirmations<E>(
    git: &mut dyn FnMut(&[&str]) -> Result<String, E>,
    range: &str,
    tip: &str,
    excluded: Option<&str>,
    adr: &str,
    text: &str,
    is_file: &mut dyn FnMut(&str) -> Result<bool, E>,
) -> Result<Vec<String>, E> {
    const NO_SIGNATURE: [&str; 2] = ["-c", "log.showSignature=false"];
    // 見るファイルが無ければ、履歴を辿らずに終える
    let mut paths = Vec::new();
    for path in confirmation_paths(text) {
        if !is_adr_path(&path) && is_file(&path)? {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    // --invert-grep で除くと --follow がその改名を見ずに辿りやめるので、件名を見て選ぶ
    let mut args = NO_SIGNATURE.to_vec();
    args.extend(["log", "--follow", "--format=%H %s", range, "--", adr]);
    let log = git(&args)?;
    let Some(last) = log
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(_, subject)| !is_renumber_subject(subject))
        .map(|(hash, _)| hash.to_string())
    else {
        return Ok(Vec::new());
    };
    let since = format!("^{last}");
    let excluded = excluded.map(|e| format!("^{e}"));
    let mut args = NO_SIGNATURE.to_vec();
    args.extend([
        "-c",
        "core.quotePath=false",
        "log",
        "--format=%x01%s",
        "--name-only",
        // マージのコミットは既定では変更を出さない。--cc で、どの親とも違う（マージの中で直した）ファイルを出す
        "--cc",
        tip,
        &since,
    ]);
    args.extend(excluded.as_deref());
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    let log = git(&args)?;
    // コミットごとに `\x01<件名>` の行と、変えたパスの行が続く
    let changed: BTreeSet<&str> = log
        .split('\x01')
        .filter_map(|commit| {
            let mut lines = commit.lines();
            let subject = lines.next()?;
            (!is_renumber_subject(subject)).then_some(lines)
        })
        .flatten()
        .filter(|l| !l.is_empty())
        .collect();
    Ok(paths
        .into_iter()
        .filter(|p| changed.contains(p.as_str()))
        .collect())
}

fn is_path_like(span: &str) -> bool {
    let name = span.rsplit('/').next().unwrap_or(span);
    !span.contains(char::is_whitespace)
        && !span.contains(['*', '<', '>', '$', '(', ':'])
        && (span.contains('/') || name.trim_start_matches('.').contains('.'))
}

/// 決定と理由が `old`（分岐点のバージョン）から変わったのに、`new` の「## 変更」に `old` に無い項が追加されていないか。
/// 誤字の修正など、決定の意味を変えない修正にも当たる（機械では区別できない）ので、注意に使う。項の形（日付、引用、理由）は
/// 見ない（#65。形の検査は書き方の揺れで誤検出が多く、レビューで見る）。
pub fn decision_changed_without_change_item(old: &str, new: &str) -> bool {
    let decision = |t| section_lines(t, &[DECISION_SECTION.ja, DECISION_SECTION.en]);
    decision(old) != decision(new)
        && change_items(new)
            .difference(&change_items(old))
            .next()
            .is_none()
}

/// 確定した後も直してよいフロントマターのキー（[`AMENDABLE_KEYS`]）を除いたフロントマターと、表題、必須の節
/// （[`REQUIRED_SECTIONS`]）と決めた時点の文脈の節（[`DECIDED_CONTEXT_SECTIONS`]）の行。推奨の節（[`RECOMMENDED_SECTIONS`]。帰結と確認）は、決定と理由の下の 3 段目に
/// あっても今の事実を書く節なので除く。補足、決定の変更を書き留める節、ほかの 2 段目の節も除く。末尾の空行は除く
/// （節を追加する前の空行は本文の変更ではない）。見出しはコードブロックの外で探す。コードブロックが閉じていなければ、
/// 全文で比べる（その違反は check が示す）。
fn body(text: &str) -> Vec<&str> {
    let Ok(outside) = markdown_lines(text) else {
        return text.lines().collect();
    };
    let headings: BTreeSet<usize> = outside
        .iter()
        .filter(|(_, l)| l.starts_with("# ") || l.starts_with("## ") || l.starts_with("### "))
        .map(|(n, _)| *n)
        .collect();
    let mut lines = text.lines().enumerate().map(|(i, l)| (i + 1, l)).peekable();
    let mut front = Vec::new();
    if lines.peek().map(|(_, l)| *l) == Some("---") {
        lines.next();
        for (_, line) in lines.by_ref() {
            if line == "---" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            // 空のキーはキーが無いのと同じ（フロントマターの形を揃えるだけの変更を本文の変更にしない）
            let empty = matches!(value.trim(), "" | "[]");
            if !empty && !AMENDABLE_KEYS.contains(&key.trim()) {
                front.push(line);
            }
        }
    }
    let named =
        |sections: &[Section], title: &str| sections.iter().any(|s| title == s.ja || title == s.en);
    // 表題の前の行（フロントマターの後の空行）と表題の行は比べる。表題は最初の 1 段目の見出しだけで、後の 1 段目の
    // 見出しは必須でない 2 段目の節と同じに扱う
    let mut seen_title = false;
    let mut in_required = true;
    let mut in_decision = false;
    let mut in_decided = true;
    let mut kept: Vec<&str> = lines
        .filter(|(n, line)| {
            if headings.contains(n) {
                let title = line.trim_start_matches('#').trim();
                if line.starts_with("# ") && !seen_title {
                    seen_title = true;
                    in_required = true;
                    in_decision = false;
                } else if line.starts_with("# ") || line.starts_with("## ") {
                    in_required =
                        named(&REQUIRED_SECTIONS, title) || named(&DECIDED_CONTEXT_SECTIONS, title);
                    in_decision = named(&[DECISION_SECTION], title);
                }
                // 決定と理由の下の帰結と確認だけが今の事実の節（MADR のテンプレートの置き方）
                in_decided = in_required
                    && !(line.starts_with("### ")
                        && in_decision
                        && named(&RECOMMENDED_SECTIONS, title));
            }
            in_decided
        })
        .map(|(_, line)| line)
        .collect();
    kept.splice(0..0, front);
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Adr<'a> {
        n: u32,
        status: &'a str,
        requires: &'a str,
        supersedes: &'a str,
        superseded_by: &'a str,
        issues: &'a str,
    }

    impl Default for Adr<'_> {
        fn default() -> Self {
            Adr {
                n: 1,
                status: "accepted",
                requires: "[]",
                supersedes: "[]",
                superseded_by: "",
                issues: "[]",
            }
        }
    }

    impl Adr<'_> {
        fn path(&self) -> String {
            format!("docs/adr/{:04}-decide-{}.md", self.n, self.n)
        }

        /// 見出しは 10 行目
        fn text(&self) -> String {
            format!(
                "---\n\
                 status: {}\n\
                 date: 2026-10-11\n\
                 requires: {}\n\
                 supersedes: {}\n\
                 superseded-by:{}\n\
                 issues: {}\n\
                 ---\n\
                 \n\
                 # ADR-{:04}: 決めたこと\n\
                 \n\
                 ## 背景\n\
                 \n\
                 ## 検討した案\n\
                 \n\
                 ## 決定と理由\n\
                 \n\
                 ### 帰結\n\
                 \n\
                 ### 確認\n",
                self.status,
                self.requires,
                self.supersedes,
                if self.superseded_by.is_empty() {
                    String::new()
                } else {
                    format!(" {}", self.superseded_by)
                },
                self.issues,
                self.n,
            )
        }
    }

    fn files(items: &[(String, String)]) -> BTreeMap<String, String> {
        items.iter().cloned().collect()
    }

    fn adrs(list: &[Adr]) -> BTreeMap<String, String> {
        list.iter().map(|a| (a.path(), a.text())).collect()
    }

    /// 見つかったものを表示の形（`<path>[:<line>]: <severity>: <message>`）にする
    fn run(adrs: &BTreeMap<String, String>) -> Vec<String> {
        shown(check(adrs, None, &BTreeMap::new()))
    }

    fn shown(found: Vec<Finding>) -> Vec<String> {
        found.iter().map(ToString::to_string).collect()
    }

    fn one(n: u32, edit: impl Fn(String) -> String) -> BTreeMap<String, String> {
        let adr = Adr {
            n,
            ..Default::default()
        };
        files(&[(adr.path(), edit(adr.text()))])
    }

    #[test]
    fn findings_show_path_line_and_severity() {
        let f = Finding {
            path: "docs/adr/0001-a.md".into(),
            line: Some(3),
            severity: Severity::Error,
            message: "m".into(),
        };
        assert_eq!(f.to_string(), "docs/adr/0001-a.md:3: error: m");
        let f = Finding {
            line: None,
            severity: Severity::Warning,
            ..f
        };
        assert_eq!(f.to_string(), "docs/adr/0001-a.md: warning: m");
    }

    #[test]
    fn well_formed_adrs_pass() {
        let set = adrs(&[
            Adr {
                n: 1,
                status: "superseded",
                superseded_by: "ADR-0002",
                ..Default::default()
            },
            Adr {
                n: 2,
                supersedes: "[ADR-0001]",
                issues: "[\"#269\"]",
                ..Default::default()
            },
            Adr {
                n: 3,
                status: "proposed",
                requires: "[ADR-0002]",
                ..Default::default()
            },
        ]);
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn readme_and_other_files_are_not_adrs() {
        let mut set = adrs(&[Adr::default()]);
        set.insert("docs/adr/README.md".into(), "# ADR\n".into());
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn unnumbered_files_are_not_adrs() {
        // claude-hooks（is_adr_path）と同じく、番号で始まらないファイルは ADR として数えない
        let mut set = adrs(&[Adr::default()]);
        set.insert("docs/adr/template.md".into(), "# template\n".into());
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn file_names_are_numbered_kebab_case() {
        let set = files(&[("docs/adr/0001-Use_F.md".into(), Adr::default().text())]);
        assert_eq!(
            run(&set),
            ["docs/adr/0001-Use_F.md: error: file name is not NNNN-kebab-case.md"]
        );
    }

    #[test]
    fn numbers_are_unique() {
        let a = Adr::default();
        let set = files(&[
            ("docs/adr/0001-a.md".into(), a.text()),
            ("docs/adr/0001-b.md".into(), a.text()),
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-a.md: error: number 0001 is also used by docs/adr/0001-b.md; \
                 renumber the record this branch added with `design-records renumber 0001` (it commits), \
                 then check with `git show` that the moved references point to the renumbered record"
            ]
        );
    }

    #[test]
    fn duplicate_issue_numbers_name_the_renumber_command_for_issues() {
        let paths = vec![
            "docs/issues/0001-a.md".to_string(),
            "docs/issues/0001-b.md".to_string(),
        ];
        assert_eq!(
            shown(check_issue_numbers(&paths)),
            [
                "docs/issues/0001-a.md: error: number 0001 is also used by docs/issues/0001-b.md; \
                 renumber the record this branch added with `design-records renumber --kind issue 0001` (it commits), \
                 then check with `git show` that the moved references point to the renumbered record"
            ]
        );
    }

    #[test]
    fn front_matter_has_exactly_the_keys() {
        let set = one(1, |t| {
            t.replace("requires: []\n", "decision-makers: [me]\n")
        });
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: front matter has no `requires`",
                "docs/adr/0001-decide-1.md: error: unexpected front matter key `decision-makers`",
            ]
        );
    }

    #[test]
    fn front_matter_must_parse() {
        let set = one(1, |t| t.replacen("---\n", "", 1));
        assert_eq!(
            run(&set),
            ["docs/adr/0001-decide-1.md: error: the file does not start with a `---` front matter"]
        );
    }

    #[test]
    fn status_and_date_take_known_values() {
        let set = one(1, |t| {
            t.replace("status: accepted", "status: approved")
                .replace("2026-10-11", "2026-02-30")
        });
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: `date` is not YYYY-MM-DD: \"2026-02-30\"",
                "docs/adr/0001-decide-1.md: error: `status` must be one of proposed, accepted, rejected, withdrawn, deferred, superseded, deprecated, not \"approved\"",
            ]
        );
    }

    #[test]
    fn title_heading_carries_the_file_number() {
        let set = one(2, |t| t.replace("# ADR-0002: ", "# ADR-0003: "));
        assert_eq!(
            run(&set),
            ["docs/adr/0002-decide-2.md:10: error: first heading must be `# ADR-0002: <title>`"]
        );
    }

    #[test]
    fn required_sections_are_errors_and_recommended_are_warnings() {
        let set = one(1, |t| {
            t.replace("## 検討した案\n", "").replace("### 確認\n", "")
        });
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: no section `検討した案` (or `Considered Options`)",
                "docs/adr/0001-decide-1.md: warning: no section `確認` (or `Confirmation`) (recommended)",
            ]
        );
    }

    #[test]
    fn rejected_adrs_need_no_recommended_sections() {
        let set = one(1, |t| {
            t.replace("status: accepted", "status: rejected")
                .replace("### 帰結\n", "")
                .replace("### 確認\n", "")
        });
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn rejected_adrs_need_required_sections() {
        let set = one(1, |t| {
            t.replace("status: accepted", "status: rejected")
                .replace("## 決定と理由\n", "")
                .replace("### 帰結\n", "")
        });
        assert_eq!(
            run(&set),
            ["docs/adr/0001-decide-1.md: error: no section `決定と理由` (or `Decision Outcome`)"]
        );
    }

    #[test]
    fn non_rejected_adrs_get_recommended_section_warnings() {
        for status in STATUSES.into_iter().filter(|s| *s != "rejected") {
            let set = one(1, |t| {
                t.replace("status: accepted", &format!("status: {status}"))
                    .replace("### 帰結\n", "")
                    .replace("### 確認\n", "")
            });
            // superseded は superseded-by が無い違反も出すので、推奨の節の warning だけを見る
            let warnings: Vec<String> = run(&set)
                .into_iter()
                .filter(|f| f.contains(": warning: "))
                .collect();
            assert_eq!(
                warnings,
                [
                    "docs/adr/0001-decide-1.md: warning: no section `帰結` (or `Consequences`) (recommended)",
                    "docs/adr/0001-decide-1.md: warning: no section `確認` (or `Confirmation`) (recommended)",
                ],
                "{status}"
            );
        }
    }

    #[test]
    fn sections_may_use_madr_english_headings() {
        let set = one(1, |t| {
            t.replace("## 背景", "## Context and Problem Statement")
                .replace("### 帰結", "### Consequences")
        });
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn headings_in_code_blocks_do_not_count() {
        let set = one(1, |t| {
            t.replace("## 決定と理由\n", "```markdown\n## 決定と理由\n```\n")
        });
        assert_eq!(
            run(&set),
            ["docs/adr/0001-decide-1.md: error: no section `決定と理由` (or `Decision Outcome`)"]
        );
    }

    #[test]
    fn unclosed_code_blocks_are_errors() {
        let set = one(1, |t| t + "```\n");
        assert_eq!(
            run(&set),
            ["docs/adr/0001-decide-1.md: error: code fence opened on line 21 is not closed"]
        );
    }

    #[test]
    fn superseded_status_and_superseded_by_go_together() {
        let set = adrs(&[
            Adr {
                n: 1,
                status: "superseded",
                ..Default::default()
            },
            Adr {
                n: 2,
                superseded_by: "ADR-0003",
                ..Default::default()
            },
            Adr {
                n: 3,
                supersedes: "[ADR-0002]",
                ..Default::default()
            },
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: status is superseded but `superseded-by` is empty",
                "docs/adr/0002-decide-2.md: error: `superseded-by` is set but status is not superseded",
            ]
        );
    }

    #[test]
    fn decided_supersedes_needs_superseded_by_on_the_old_adr() {
        let set = adrs(&[
            Adr {
                n: 1,
                ..Default::default()
            },
            Adr {
                n: 2,
                supersedes: "[ADR-0001]",
                ..Default::default()
            },
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0002-decide-2.md: error: supersedes ADR-0001, but ADR-0001 is not superseded-by ADR-0002"
            ]
        );
    }

    #[test]
    fn undecided_supersedes_leaves_the_old_adr_in_effect() {
        // 決める前の ADR が置き換える予定の ADR は、まだ採用中
        for status in ["proposed", "deferred", "rejected", "withdrawn"] {
            let set = adrs(&[
                Adr {
                    n: 1,
                    ..Default::default()
                },
                Adr {
                    n: 2,
                    status,
                    supersedes: "[ADR-0001]",
                    ..Default::default()
                },
            ]);
            assert_eq!(run(&set), Vec::<String>::new(), "{status}");
        }
    }

    #[test]
    fn superseded_by_needs_supersedes_on_the_new_adr() {
        let set = adrs(&[
            Adr {
                n: 1,
                status: "superseded",
                superseded_by: "ADR-0002",
                ..Default::default()
            },
            Adr {
                n: 2,
                status: "proposed",
                ..Default::default()
            },
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: superseded-by ADR-0002, but ADR-0002 does not supersede ADR-0001"
            ]
        );
    }

    #[test]
    fn old_adr_is_superseded_only_after_the_new_one_took_effect() {
        // 置き換える側が決まる前は、古い ADR はまだ採用中
        for status in ["proposed", "deferred", "rejected", "withdrawn"] {
            let set = adrs(&[
                Adr {
                    n: 1,
                    status: "superseded",
                    superseded_by: "ADR-0002",
                    ..Default::default()
                },
                Adr {
                    n: 2,
                    status,
                    supersedes: "[ADR-0001]",
                    ..Default::default()
                },
            ]);
            assert_eq!(
                run(&set),
                [format!(
                    "docs/adr/0001-decide-1.md: error: superseded-by ADR-0002, but ADR-0002 is {status}"
                )],
                "{status}"
            );
        }
    }

    #[test]
    fn adr_references_name_existing_adrs() {
        let set = adrs(&[Adr {
            n: 1,
            requires: "[ADR-0009, \"0002\"]",
            ..Default::default()
        }]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: `requires` item \"0002\" is not ADR-NNNN",
                "docs/adr/0001-decide-1.md: error: `requires` names ADR-0009, which does not exist",
            ]
        );
    }

    /// `adr` のフロントマターの末尾に `extra` の行を追加した組
    fn with_front(adr: Adr, extra: &str) -> (String, String) {
        let text = adr
            .text()
            .replacen("---\n\n#", &format!("{extra}---\n\n#"), 1);
        (adr.path(), text)
    }

    #[test]
    fn amends_and_amended_by_link_partial_amendments_both_ways() {
        let set = files(&[
            with_front(
                Adr {
                    n: 1,
                    ..Default::default()
                },
                "amended-by: [ADR-0002, ADR-0003]\n",
            ),
            with_front(
                Adr {
                    n: 2,
                    requires: "[ADR-0001]",
                    ..Default::default()
                },
                "amends: [ADR-0001]\n",
            ),
            with_front(
                Adr {
                    n: 3,
                    status: "superseded",
                    superseded_by: "ADR-0004",
                    ..Default::default()
                },
                "amends: [ADR-0001]\n",
            ),
            with_front(
                Adr {
                    n: 4,
                    supersedes: "[ADR-0003]",
                    ..Default::default()
                },
                "",
            ),
        ]);
        assert_eq!(run(&set), Vec::<String>::new());
    }

    #[test]
    fn amends_and_amended_by_name_existing_adrs() {
        let set = files(&[with_front(
            Adr {
                n: 1,
                ..Default::default()
            },
            "amends: [ADR-0009]\namended-by: [\"0002\"]\n",
        )]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: `amended-by` item \"0002\" is not ADR-NNNN",
                "docs/adr/0001-decide-1.md: error: `amends` names ADR-0009, which does not exist",
            ]
        );
    }

    #[test]
    fn decided_amends_needs_amended_by_on_the_old_adr() {
        let set = files(&[
            with_front(
                Adr {
                    n: 1,
                    ..Default::default()
                },
                "",
            ),
            with_front(
                Adr {
                    n: 2,
                    ..Default::default()
                },
                "amends: [ADR-0001]\n",
            ),
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0002-decide-2.md: error: amends ADR-0001, but ADR-0001 is not amended-by ADR-0002"
            ]
        );
    }

    #[test]
    fn undecided_amends_leaves_the_old_adr_whole() {
        for status in ["proposed", "deferred", "rejected", "withdrawn"] {
            let set = files(&[
                with_front(
                    Adr {
                        n: 1,
                        ..Default::default()
                    },
                    "",
                ),
                with_front(
                    Adr {
                        n: 2,
                        status,
                        ..Default::default()
                    },
                    "amends: [ADR-0001]\n",
                ),
            ]);
            assert_eq!(run(&set), Vec::<String>::new(), "{status}");
        }
    }

    #[test]
    fn amended_by_needs_amends_on_the_new_adr() {
        let set = files(&[
            with_front(
                Adr {
                    n: 1,
                    ..Default::default()
                },
                "amended-by: [ADR-0002]\n",
            ),
            with_front(
                Adr {
                    n: 2,
                    ..Default::default()
                },
                "",
            ),
        ]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: amended-by ADR-0002, but ADR-0002 does not amend ADR-0001"
            ]
        );
    }

    #[test]
    fn old_adr_is_amended_only_after_the_new_one_took_effect() {
        for status in ["proposed", "deferred", "rejected", "withdrawn"] {
            let set = files(&[
                with_front(
                    Adr {
                        n: 1,
                        ..Default::default()
                    },
                    "amended-by: [ADR-0002]\n",
                ),
                with_front(
                    Adr {
                        n: 2,
                        status,
                        ..Default::default()
                    },
                    "amends: [ADR-0001]\n",
                ),
            ]);
            assert_eq!(
                run(&set),
                [format!(
                    "docs/adr/0001-decide-1.md: error: amended-by ADR-0002, but ADR-0002 is {status}"
                )],
                "{status}"
            );
        }
    }

    #[test]
    fn only_decisions_in_effect_are_amended() {
        for status in ["proposed", "deferred", "rejected", "withdrawn"] {
            let set = files(&[
                with_front(
                    Adr {
                        n: 1,
                        status,
                        ..Default::default()
                    },
                    "amended-by: [ADR-0002]\n",
                ),
                with_front(
                    Adr {
                        n: 2,
                        ..Default::default()
                    },
                    "amends: [ADR-0001]\n",
                ),
            ]);
            assert_eq!(
                run(&set),
                [
                    format!(
                        "docs/adr/0001-decide-1.md: error: `amended-by` is set but status is {status}"
                    ),
                    format!(
                        "docs/adr/0002-decide-2.md: error: amends ADR-0001, but ADR-0001 is {status}"
                    ),
                ],
                "{status}"
            );
        }
    }

    #[test]
    fn adrs_do_not_amend_themselves() {
        let set = files(&[with_front(
            Adr {
                n: 1,
                ..Default::default()
            },
            "amends: [ADR-0001]\namended-by: [ADR-0001]\n",
        )]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: `amended-by` names the ADR itself",
                "docs/adr/0001-decide-1.md: error: `amends` names the ADR itself",
            ]
        );
    }

    #[test]
    fn issues_are_hash_numbers() {
        let set = adrs(&[Adr {
            issues: "[\"#12\", \"12\", \"#x\"]",
            ..Default::default()
        }]);
        assert_eq!(
            run(&set),
            [
                "docs/adr/0001-decide-1.md: error: `issues` item \"#x\" is not #<number>",
                "docs/adr/0001-decide-1.md: error: `issues` item \"12\" is not #<number>",
            ]
        );
    }

    #[test]
    fn issues_name_existing_files_when_the_repository_keeps_docs_issues() {
        let set = adrs(&[Adr {
            issues: "[\"#0058\", \"#0059\"]",
            ..Default::default()
        }]);
        let known = BTreeSet::from([58]);
        assert_eq!(
            shown(check(&set, Some(&known), &BTreeMap::new())),
            [
                "docs/adr/0001-decide-1.md: error: `issues` names #0059, which does not exist in docs/issues"
            ]
        );
    }

    #[test]
    fn mentions_of_superseded_adrs_are_warnings() {
        let set = adrs(&[
            Adr {
                n: 1,
                status: "superseded",
                superseded_by: "ADR-0002",
                ..Default::default()
            },
            Adr {
                n: 2,
                supersedes: "[ADR-0001]",
                ..Default::default()
            },
        ]);
        let scanned = files(&[
            (
                "README.md".into(),
                "ADR-0002 に従う\n```\nADR-0001\n```\n古くは ADR-0001\n".into(),
            ),
            ("src/main.rs".into(), "// ADR-0001 による\n".into()),
            // ADR の中の参照は置き換えの経緯なので見ない
            ("docs/adr/0002-decide-2.md".into(), "ADR-0001\n".into()),
        ]);
        assert_eq!(
            shown(check(&set, None, &scanned)),
            [
                "README.md:5: warning: ADR-0001 is superseded by ADR-0002",
                "src/main.rs:1: warning: ADR-0001 is superseded by ADR-0002",
            ]
        );
    }

    const BODY: &str = "---\nstatus: accepted\ndate: 2026-10-01\n---\n\n# ADR-0001: a\n\n## 背景\n\n文\n\n## 補足\n\n- 前\n";

    #[test]
    fn front_matter_and_notes_changes_keep_the_body() {
        let new = BODY
            .replace("status: accepted", "status: superseded")
            .replace("2026-10-01", "2026-10-11")
            + "- 2026-10-11: 追記\n";
        assert!(!body_changed(BODY, &new));
    }

    #[test]
    fn other_front_matter_changes_change_the_body() {
        // 確定した後に直してよいフロントマターは status、superseded-by、date だけ
        let old = BODY.replace("date: 2026-10-01\n", "date: 2026-10-01\nsupersedes: []\n");
        assert!(body_changed(
            &old,
            &old.replace("supersedes: []", "supersedes: [ADR-0003]")
        ));
    }

    #[test]
    fn adding_empty_keys_keeps_the_body() {
        // 空のキーはキーが無いのと同じ（フロントマターの形を揃えるだけの変更）
        let new = BODY.replace(
            "date: 2026-10-01\n",
            "date: 2026-10-01\nrequires: []\nsuperseded-by:\nissues: []\n",
        );
        assert!(!body_changed(BODY, &new));
    }

    #[test]
    fn adding_amends_and_amended_by_keeps_the_body() {
        // 一部の置き換えは、確定した後に両方の ADR に追記する
        let new = BODY.replace(
            "date: 2026-10-01\n",
            "date: 2026-10-01\namends: [ADR-0002]\namended-by: [ADR-0003, ADR-0004]\n",
        );
        assert!(!body_changed(BODY, &new));
    }

    #[test]
    fn english_notes_section_is_also_open() {
        let old = BODY.replace("## 補足", "## More Information");
        assert!(!body_changed(
            &old,
            &(old.clone() + "- 2026-10-11: added\n")
        ));
    }

    #[test]
    fn hashes_in_code_blocks_do_not_end_or_start_notes() {
        let new =
            BODY.to_string() + "```bash\n# comment\n## not a heading\n```\n- 2026-10-11: 追記\n";
        assert!(!body_changed(BODY, &new));
        let old = BODY.replace("文\n", "文\n\n```markdown\n## 補足\n```\n\nあと\n");
        assert!(body_changed(&old, &old.replace("あと", "別")));
    }

    #[test]
    fn other_changes_change_the_body() {
        assert!(body_changed(BODY, &BODY.replace("文", "別の文")));
    }

    const SECTIONS: &str = "---\nstatus: accepted\ndate: 2026-10-01\n---\n\n# ADR-0001: a\n\n\
        ## 背景\n\n背\n\n## 検討した案\n\n- 案\n\n## 決定と理由\n\n決\n\n\
        ### 帰結\n\n帰\n\n### 確認\n\n確\n\n## 補足\n\n- 前\n";

    #[test]
    fn decided_sections_change_the_body() {
        // 背景、検討した案、決定と理由は、決めた時点の記録
        for (from, to) in [("背\n", "別\n"), ("- 案\n", "- 別\n"), ("決\n", "別\n")] {
            assert!(
                body_changed(SECTIONS, &SECTIONS.replace(from, to)),
                "{from}"
            );
        }
    }

    #[test]
    fn drivers_and_pros_and_cons_change_the_body() {
        // 決定の要因と各案の長所と短所も、決めた時点の文脈（英語の原文の見出しでも）
        for heading in [
            "決定の要因",
            "Decision Drivers",
            "各案の長所と短所",
            "Pros and Cons of the Options",
        ] {
            let old = SECTIONS.replace("## 補足", &format!("## {heading}\n\nx\n\n## 補足"));
            assert!(
                body_changed(&old, &old.replace("\nx\n", "\ny\n")),
                "{heading}"
            );
        }
    }

    #[test]
    fn confirmation_paths_are_the_path_like_code_spans_of_the_confirmation_section() {
        let text = "# t\n\n## 背景\n\n`a/no.rs`\n\n## 決定と理由\n\n### 確認\n\n\
                    - `src/a.rs` と `.claude/x.sh`、`cargo test`、`https://x/y`、`a/*.md`\n\
                    - `Cargo.toml` と `src/a.rs`\n\n### 帰結\n\n`out/side.rs`\n\n\
                    ## Confirmation\n\n`b/c.rs`\n\n```\n## 補足\n```\n`d/e.rs`\n\n## 補足\n\n`f/g.rs`\n";
        assert_eq!(
            confirmation_paths(text),
            ["src/a.rs", ".claude/x.sh", "Cargo.toml", "b/c.rs", "d/e.rs"]
        );
    }

    #[test]
    fn consequences_and_confirmation_keep_the_body() {
        // 帰結と確認は今の事実を書く節（決定と理由の下の 3 段目でも、2 段目でも）
        let new = SECTIONS
            .replace("帰\n", "帰\n- 追記\n")
            .replace("確\n", "別\n");
        assert!(!body_changed(SECTIONS, &new));
        let old = SECTIONS
            .replace("### 帰結", "## 帰結")
            .replace("### 確認", "## Confirmation");
        let new = old.replace("帰\n", "別\n").replace("確\n", "別\n");
        assert!(!body_changed(&old, &new));
    }

    #[test]
    fn other_subsections_of_the_decision_change_the_body() {
        // 決定と理由の下の、帰結と確認でない 3 段目の節は決定の一部
        let old = SECTIONS.replace("## 補足", "### 採らなかった案\n\nx\n\n## 補足");
        assert!(body_changed(&old, &old.replace("\nx\n", "\ny\n")));
    }

    #[test]
    fn consequences_under_other_decided_sections_change_the_body() {
        // 帰結と確認の見出しを今の事実の節として扱うのは、決定と理由の下に置いたときだけ
        let old = SECTIONS.replace("- 案\n", "- 案\n\n### 確認\n\n案の確認\n");
        assert!(body_changed(&old, &old.replace("案の確認", "別")));
    }

    #[test]
    fn later_top_level_headings_do_not_reopen_the_decided_sections() {
        // 表題は最初の 1 段目の見出しだけ。補足の中の 1 段目の見出しの後も補足のまま
        let old = SECTIONS.to_string() + "\n# 引用\n\nx\n";
        assert!(!body_changed(&old, &old.replace("\nx\n", "\ny\n")));
    }

    #[test]
    fn adding_issues_keeps_the_body() {
        // 帰結に書いた残りの issue は、確定した後もフロントマターの issues に追加する
        let old = SECTIONS.replace("date: 2026-10-01\n", "date: 2026-10-01\nissues: [\"#1\"]\n");
        assert!(!body_changed(
            &old,
            &old.replace("[\"#1\"]", "[\"#1\", \"#2\"]")
        ));
    }

    #[test]
    fn changes_section_and_other_sections_keep_the_body() {
        // 決定の変更を書き留める節と、3 つの節のほかの節
        let new = SECTIONS.to_string() + "\n## 変更\n\n- 2026-10-29: 「決」を改めた。理由\n";
        assert!(!body_changed(SECTIONS, &new));
        let old = SECTIONS.to_string() + "\n## 付録\n\nx\n";
        assert!(!body_changed(&old, &old.replace("\nx\n", "\ny\n")));
    }

    #[test]
    fn decision_change_needs_a_new_change_item() {
        let edited = SECTIONS.replace("決\n", "別\n");
        assert!(decision_changed_without_change_item(SECTIONS, &edited));
        let item = "\n## 変更\n\n- 2026-11-01: 「決」を改めた。前は「決」。理由\n";
        assert!(!decision_changed_without_change_item(
            SECTIONS,
            &(edited.clone() + item)
        ));
        // 項が既にあるだけでは追加したことにならない
        let old = SECTIONS.to_string() + item;
        assert!(decision_changed_without_change_item(
            &old,
            &old.replace("決\n", "別\n")
        ));
        // 帰結と確認、ほかの節の変更は決定の変更ではない
        assert!(!decision_changed_without_change_item(
            SECTIONS,
            &SECTIONS.replace("帰\n", "別\n").replace("前\n", "後\n")
        ));
    }
}
