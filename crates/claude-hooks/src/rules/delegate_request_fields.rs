//! delegate-request-fields: /delegate を呼ぶ Agent の依頼に、定型の 6 つの欄がそろっているかを確かめる
//!
//! 依頼の定型（~/.claude/skills/delegate/references/requesting.md）は、事実を「前提」の欄に
//! 1 行ずつ分けて書かせる。欄が欠けると、書く側は出典を開いたかを見返せず、受ける側は本文から事実を拾い出す。
//! 欄の有無は依頼の文字列だけで決まるので、送る前にここで判定する。
//!
//! - 依頼の保存先: prompt の空でない最初の行に「依頼文は <絶対パス> にある」（パスは `` ` `` か「」で囲んでもよい。空白を含むパスは囲む）が
//!   あれば、そのファイル。無ければ prompt。2 行目以降の同じ句は、ほかの依頼文への言及として扱う
//! - 対象: prompt か依頼のファイルの、空でない最初の行に「/delegate を呼び、」（呼ぶ。、呼んで、）がある呼び出し。定型の
//!   1 行目がこの句なので、/delegate に触れるだけの prompt（/delegate を調べる依頼、差分の引用）は見ない
//! - 見出し: 行頭が欄の名前で始まり、直後に `:` か `（…）:` が続く行（`前提:`、`前提（確かめていない）:`）。`（…）` の
//!   中には 1 段の入れ子の括弧を入れてよい（出典を括弧で添える）
//! - 「変える範囲」の欄の内容: 見出し（`（…）` の限定を含む）から次の欄の見出し（無ければ依頼の終わり）までに
//!   `issue` の語（大文字と小文字を区別しない。`docs/issues` も当たる）があること。サブエージェントが作業中に見つけた別の
//!   トピックを、範囲の外だとして報告にだけ残さないため。語があるかだけを見て、否定の文（「issue は作らない」）は
//!   見分けない
//!
//! - description: 先頭が英字で始まるモデル名（`Opus`、`Sonnet 4.6`）と `:`（全角の `：` も）であること。model を渡した
//!   呼び出しは、その名前で始まること（大文字と小文字を区別しない）。subagent_type が fork なら model は無視されて親の
//!   モデルで走るので、model とは照らさない。親のモデル名は hook から分からないので、model の無い呼び出しは形だけを見る
//!
//! ほかの欄の内容（本文の事実）は判定しない。エスケープはない（欄を直す以外に直す方法が無いため）。

use super::Rule;
use crate::input::Input;
use crate::output::Finding;
use crate::shell::Shell;
use regex::Regex;
use std::sync::LazyLock;

pub struct DelegateRequestFields;

/// 定型の欄の名前（references/requesting.md の定型の見出しと同じ順）
const FIELDS: [&str; 6] = [
    "リポジトリ",
    "ブランチ",
    "何をするか",
    "前提",
    "完成の形",
    "変える範囲",
];

/// /delegate を呼ぶ句。活用の形と、その後の句読点か行末までを見る。「呼ばずに」「呼びません」「呼ぶ必要はない」は
/// 呼ばない文なので、語の途中で切れる形を数えない
static CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/delegate\s*を呼(?:び|ぶ|んで)(?:[、。,.\s]|$)").unwrap());

/// 依頼のファイルを指す句。パスは `/`、`~`、`.` か、Windows のドライブ（`C:\`、`C:/`）で始まるものだけを見る
/// （「依頼文は下にある」は指していない）。絶対パスかは句を見つけた後に確かめ、拒否の文言で修正方法を示す。
/// 囲んだパス（`` ` `` と「」）は閉じる記号までを取り、空白を含んでよい（Windows のユーザー名には空白が入りうる）。
/// 内側の前後の空白は取り除く。囲まないパスは空白で切る（空白を許すと、パスの後の本文の「にある」まで取り込む）
static POINTER: LazyLock<Regex> = LazyLock::new(|| {
    const START: &str = r"(?:[/~.]|[A-Za-z]:[\\/])";
    Regex::new(&format!(
        r"依頼文は\s*(?:`\s*({START}[^`\n]*?)\s*`|「\s*({START}[^」\n]*?)\s*」|({START}[^\s`「」]*?))\s*にある"
    ))
    .unwrap()
});

/// POINTER に当たった句のパス（囲み方ごとの組のどれか 1 つに入る）
fn pointed_path<'a>(c: &regex::Captures<'a>) -> &'a str {
    (1..=3)
        .find_map(|i| c.get(i))
        .expect("POINTER の 3 つの組のどれかが当たる")
        .as_str()
}

/// 依頼のファイルを指そうとしたが、POINTER として読めない句（空白を含む囲まないパス、閉じ忘れた囲み）。prompt の
/// 側の欄が欠けたとき、欄を prompt に追加するよう示す代わりに、句の修正方法を示すために見る
static UNREADABLE_POINTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"依頼文は\s*[`「]?\s*(?:[/~.]|[A-Za-z]:[\\/])[^\n]*?にある").unwrap()
});

/// 句の囲み方の案内（拒否の文に添える）
const QUOTE_HINT: &str = "空白を含むパスは `` ` `` か「」で囲み、囲むなら閉じる記号まで書きます（囲まないパスは空白で切ります）";

/// 内容を判定する欄（`FIELDS` の添字）と、その欄に要る語
const SCOPE: usize = 5;
const SCOPE_WORD: &str = "issue";

/// description の先頭のモデル名（1 語の英字の名前と、数字で始まるバージョンの 1 語まで）と区切りのコロン
static MODEL_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z][A-Za-z0-9.\-]*(?: [0-9][A-Za-z0-9.\-]*)?)\s*[:：]").unwrap()
});

/// description の先頭のモデル名の誤り。合っていれば None
fn description_error(input: &Input) -> Option<String> {
    let Some(c) = MODEL_HEAD.captures(&input.description) else {
        return Some("先頭がモデル名と `:` で始まりません".to_string());
    };
    let model = input.model.trim();
    if !model.is_empty()
        && input.subagent_type != "fork"
        && !c[1]
            .to_ascii_lowercase()
            .starts_with(&model.to_ascii_lowercase())
    {
        return Some(format!(
            "先頭のモデル名 `{}` が、渡した model の `{model}` と違います",
            &c[1]
        ));
    }
    None
}

/// description の先頭のモデル名の誤りの拒否。合っていれば None
fn description_finding(input: &Input) -> Option<Finding> {
    description_error(input).map(|error| {
        Finding::Deny(format!(
                "/delegate を呼ぶ Agent の description の{error}（description: 「{}」）。\n\
                 サブエージェントに触れる報告と通知で、どのモデルのサブエージェントかを見分けるため、description の先頭にモデル名を書きます（~/.claude/skills/delegate/references/requesting.md）。\n\
                 判定: 先頭が英字のモデル名（`Opus`、`Sonnet 4.6` など）と `:` で始まるかを見ます。model を渡した呼び出しは、その名前で始まるかも見ます（subagent_type が fork なら model は無視されるので見ません）。\n\
                 修正方法: description を `<モデル名>: <作業>` の形（例: `Opus: 履歴の書き換えツールの PR`）にして、Agent を呼び直してください。model を渡すときはそのモデルの名前を、渡さないときと fork は親のモデルの名前を書きます。",
                input.description,
            ))
    })
}

/// 依頼のファイルの大きさの上限。hook は Agent の呼び出しを待たせるので、依頼文より大きいものを読まない
const MAX_REQUEST_BYTES: u64 = 1 << 20;

/// 見出しの限定 `（…）` の中は、`）` と改行以外の文字か、1 段の入れ子 `（…）` の並び（ADR-0061）。入れ子を許すのは、
/// 限定の中で出典を括弧で添えた見出しを見落とさないため。2 段以上の入れ子は `（` を文字として読める位置の
/// ものだけ通る。貪欲な `（.*）` にしないのは、限定が閉じた後に本文が続く行を見出しに数えるため
/// （試して捨てた方式と反例は #70）
static HEADINGS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    FIELDS
        .iter()
        .map(|f| Regex::new(&format!(r"(?m)^{f}(?:（(?:（[^（）\n]*）|[^）\n])*）)?:")).unwrap())
        .collect()
});

/// 「変える範囲」の欄（見出しの行頭から、次の欄の見出しの行頭か依頼の終わりまで。見出しの `（…）` の限定も含む）の並び。
/// 欄が無ければ空
fn scope_bodies(request: &str) -> Vec<&str> {
    let starts: Vec<usize> = HEADINGS
        .iter()
        .flat_map(|h| h.find_iter(request).map(|m| m.start()))
        .collect();
    HEADINGS[SCOPE]
        .find_iter(request)
        .map(|m| {
            let end = starts
                .iter()
                .copied()
                .filter(|&s| s > m.start())
                .min()
                .unwrap_or(request.len());
            &request[m.start()..end]
        })
        .collect()
}

fn first_line(text: &str) -> &str {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("")
}

/// 空でない最初の行が /delegate を呼ぶ句を持つか
fn calls_delegate(text: &str) -> bool {
    CALL.is_match(first_line(text))
}

/// 依頼のファイルを読む。通常のファイルでないもの（FIFO やデバイス）は、読むと hook が止まるので読まない
fn read_request(path: &str) -> Result<String, String> {
    let path = &*crate::shell::native(path);
    if !std::path::Path::new(path).is_absolute() {
        return Err("絶対パスではありません".to_string());
    }
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("通常のファイルではありません".to_string());
    }
    if meta.len() > MAX_REQUEST_BYTES {
        return Err(format!("{MAX_REQUEST_BYTES} バイトを超えます"));
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

impl Rule for DelegateRequestFields {
    fn name(&self) -> &'static str {
        "delegate-request-fields"
    }

    fn tools(&self) -> &'static [&'static str] {
        &["Agent"]
    }

    fn check(&self, input: &Input, _shell: &Shell) -> Vec<Finding> {
        let prompt_calls = calls_delegate(&input.prompt);
        // place は欠けた欄を書いた場所、target は欄を追加する先（拒否の文言に使う）
        let (request, place, target) = match POINTER.captures(first_line(&input.prompt)) {
            Some(c) => {
                let path = pointed_path(&c);
                match read_request(path) {
                    Ok(text) if prompt_calls || calls_delegate(&text) => {
                        (text, format!("依頼文のファイル {path}"), "ファイル")
                    }
                    Ok(_) => return Vec::new(),
                    Err(e) if prompt_calls => {
                        let mut findings = vec![Finding::Deny(format!(
                            "/delegate の依頼文のファイル {path} を読めません（{e}）。欄がそろっているかを判定できないので止めました。\nファイルを書いてから呼び直すか、prompt の 1 行目の「依頼文は <絶対パス> にある」のパスを直してください（`~` や相対のパスは使えません。{QUOTE_HINT}）。"
                        ))];
                        findings.extend(description_finding(input));
                        return findings;
                    }
                    // /delegate を呼ぶかは読めないファイルの側にあるかもしれないが、prompt が呼ばないなら対象と決められない
                    Err(_) => return Vec::new(),
                }
            }
            None if prompt_calls => (
                input.prompt.clone(),
                "Agent の prompt".to_string(),
                "prompt",
            ),
            None => return Vec::new(),
        };
        let missing: Vec<&str> = FIELDS
            .iter()
            .zip(HEADINGS.iter())
            .filter(|(_, heading)| !heading.is_match(&request))
            .map(|(f, _)| *f)
            .collect();
        if !missing.is_empty()
            && target == "prompt"
            && UNREADABLE_POINTER.is_match(first_line(&input.prompt))
        {
            let mut findings = vec![Finding::Deny(format!(
                "/delegate の依頼の prompt の 1 行目「依頼文は … にある」から、依頼文のファイルのパスを読み取れません。\
                 prompt を依頼として判定すると、定型の欄がそろっていません（欠けた欄: {}）。\n\
                 修正方法: 依頼をファイルに置いたなら、1 行目の句を「依頼文は <絶対パス> にある」の形に直して、Agent を呼び直してください（{QUOTE_HINT}）。",
                missing.join("、"),
            ))];
            findings.extend(description_finding(input));
            return findings;
        }
        let mut findings = Vec::new();
        if !missing.is_empty() {
            findings.push(Finding::Deny(format!(
                "/delegate を呼ぶ依頼に定型の欄がそろっていません（{place}）。欠けた欄: {}\n\
                 依頼は 6 つの欄（{}）を見出しにして書きます。事実を「前提」の欄に 1 行ずつ出典とともに分けると、書く側は出典を開いたかを見返せ、受ける側は欄を順に確かめられます（~/.claude/skills/delegate/references/requesting.md）。\n\
                 判定: 行頭が欄の名前で始まり、直後に「:」か「（…）:」が続く行を見出しとします（例: `前提:`、`前提（確かめていない）:`。括弧の中に出典の括弧を 1 段まで入れられます）。箇条書きの中や、コロンの無い行は数えません。事実を使わない依頼は `前提: なし` と書きます。\n\
                 修正方法: 欠けた欄を見出しつきで{}に追加して、Agent を呼び直してください。依頼をファイルに置くときは、prompt の 1 行目に「依頼文は <絶対パス> にある」と書くと、そのファイルを判定します（空白を含むパスは `` ` `` か「」で囲みます）。",
                missing.join("、"),
                FIELDS.join("、"),
                target,
            )));
        }
        findings.extend(description_finding(input));
        let bodies = scope_bodies(&request);
        if !bodies.is_empty()
            && !bodies
                .iter()
                .any(|b| b.to_ascii_lowercase().contains(SCOPE_WORD))
        {
            findings.push(Finding::Deny(format!(
                "/delegate を呼ぶ依頼の「{scope}」の欄に issue の保存先がありません（{place}）。\n\
                 サブエージェントは作業中に見つけた別のトピック（既存の不具合、残った作業）を issue に書きますが、欄に issue が無いと範囲の外だとして報告にだけ書き、親が気づかなければ残りが失われます（依頼する側の文の規則だけでは守られませんでした）。\n\
                 判定: 「{scope}」の見出しから次の欄の見出しまで（無ければ依頼の終わりまで）に `issue` の語（大文字と小文字は区別しない。`docs/issues/` も当たる）があることを見ます。\n\
                 修正方法: 「{scope}」の欄に、リポジトリの issue の保存先（`docs/issues/`、または「GitHub の issue（新しい issue の作成と、#N への追記）」）を追加して、Agent を呼び直してください。",
                scope = FIELDS[SCOPE],
            )));
        }
        findings
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::TempDir;
    use super::*;

    const COMPLETE: &str = "最初に /delegate を呼び、その手順に従って進める。

リポジトリ: /home/u/repo
ブランチ: feat/x
何をするか: x を直す
前提:
- y は z（docs/a.md）
完成の形: テストが通る
変える範囲: src/、GitHub の issue（作成と追記）
";

    fn check(prompt: &str) -> Vec<Finding> {
        check_agent(serde_json::json!({ "prompt": prompt, "description": "Opus: d" }))
    }

    /// Agent の tool_input をそのまま渡す
    fn check_agent(tool_input: serde_json::Value) -> Vec<Finding> {
        let raw = serde_json::json!({
            "tool_name": "Agent",
            "cwd": "/",
            "tool_input": tool_input,
        })
        .to_string();
        let input = Input::parse(&raw).unwrap();
        DelegateRequestFields.check(&input, &Shell::parse(""))
    }

    fn deny_reason(findings: &[Finding]) -> &str {
        match findings {
            [Finding::Deny(reason)] => reason,
            _ => panic!("deny が 1 つではない"),
        }
    }

    fn pointer(path: &std::path::Path) -> String {
        format!(
            "依頼文は `{}` にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼んで、その手順に従って進める。",
            path.display()
        )
    }

    #[test]
    fn request_with_all_fields_passes() {
        assert!(check(COMPLETE).is_empty());
    }

    #[test]
    fn premise_heading_may_carry_a_parenthesized_qualifier() {
        let prompt = COMPLETE.replace(
            "前提:\n",
            "前提（出典で確かめたもの）:\n- a（b）\n前提（確かめていない。確かめることが作業の一部）:\n",
        );
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn premise_qualifier_may_contain_any_parentheses() {
        // 限定の中の 1 段の入れ子の括弧と、文字として挙げた括弧と、閉じ忘れの括弧は、見出しを妨げない
        for heading in [
            "前提（コードの行は main abc1234。親が主な行（`HistoryFile` 688 行目）を確かめた）:\n",
            "前提（a（b）c）:\n",
            "前提（見出しの「（」を数える）:\n",
            "前提（確かめていない（出典は下）:\n",
        ] {
            let prompt = COMPLETE.replace("前提:\n", heading);
            assert!(check(&prompt).is_empty(), "{heading}");
        }
    }

    #[test]
    fn line_whose_qualifier_closes_before_more_text_is_not_a_heading() {
        // 限定が閉じた後に本文が続く行は、後ろに `）:` があっても見出しにしない
        for line in [
            "前提（親が確かめた範囲）は下のとおり（出典は ADR-0061）:\n",
            "前提（a（b）c）d）:\n",
            "前提（a（b（c）d）e）:\n",
            "前提（a）は b\n",
        ] {
            let prompt = COMPLETE.replace("前提:\n", line);
            let findings = check(&prompt);
            assert!(deny_reason(&findings).contains("欠けた欄: 前提"), "{line}");
        }
    }

    #[test]
    fn missing_fields_are_denied_by_name() {
        let prompt = COMPLETE
            .replace("前提:\n- y は z（docs/a.md）\n", "")
            .replace("完成の形: テストが通る\n", "");
        let findings = check(&prompt);
        let reason = deny_reason(&findings);
        assert!(reason.contains("欠けた欄: 前提、完成の形"), "{reason}");
    }

    #[test]
    fn missing_fields_reason_points_to_the_requester_guide() {
        // 依頼の定型は親だけが読む references/requesting.md にあり、サブエージェントの読む references/working.md には無い
        let prompt = COMPLETE.replace("完成の形: テストが通る\n", "");
        let reason = deny_reason(&check(&prompt)).to_string();
        assert!(
            reason.contains("~/.claude/skills/delegate/references/requesting.md"),
            "{reason}"
        );
        assert!(!reason.contains("SKILL.md"), "{reason}");
    }

    #[test]
    fn heading_must_start_the_line_and_be_followed_by_a_colon() {
        // 箇条書きの中の語や、コロンの無い語は見出しとして数えない
        let prompt = COMPLETE.replace("前提:\n", "- 前提: なし\n前提は下のとおり\n");
        let findings = check(&prompt);
        assert!(deny_reason(&findings).contains("欠けた欄: 前提"));
    }

    #[test]
    fn prompt_without_delegate_is_not_checked() {
        for prompt in [
            "/code-review high /home/u/repo-feat-x",
            "Explore the hooks crate and report where tool_name is read",
            "/delegated の語や ~/.claude/skills/delegate/SKILL.md のパスを読む依頼は対象外",
        ] {
            assert!(check(prompt).is_empty(), "{prompt}");
        }
    }

    #[test]
    fn prompt_that_only_mentions_delegate_is_not_checked() {
        // /delegate を呼ぶ依頼は 1 行目に「/delegate を呼び」を書く。2 行目以降の引用や、呼ばない文は対象外
        for prompt in [
            "/delegate の手順がどこで前提の欄を確かめるか調べて",
            "/delegate を呼ばずに、この worktree で直接直す",
            "/delegate を呼ぶ必要はない。この worktree で直接直す",
            "/delegate を呼びません。",
            "次の差分をレビューする\n+最初に /delegate を呼び、その手順に従って進める。",
        ] {
            assert!(check(prompt).is_empty(), "{prompt}");
        }
    }

    #[test]
    fn request_file_whose_first_line_calls_delegate_is_checked() {
        let tmp = TempDir::new("file-first-line");
        let path = tmp.0.join("brief.md");
        std::fs::write(&path, COMPLETE.replace("完成の形: テストが通る\n", "")).unwrap();
        let prompt = format!("依頼文は `{}` にある。Read で読んで従う。", path.display());
        assert!(deny_reason(&check(&prompt)).contains("欠けた欄: 完成の形"));
    }

    #[test]
    fn request_file_that_does_not_call_delegate_is_not_checked() {
        let tmp = TempDir::new("file-other");
        let path = tmp.0.join("brief.md");
        std::fs::write(&path, "/retro を回す。\n").unwrap();
        let prompt = format!("依頼文は `{}` にある。Read で読んで従う。", path.display());
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn delegate_request_without_any_field_lists_all_six() {
        let findings = check("最初に /delegate を呼ぶ。x を直す。");
        let reason = deny_reason(&findings);
        assert!(
            reason
                .contains("欠けた欄: リポジトリ、ブランチ、何をするか、前提、完成の形、変える範囲"),
            "{reason}"
        );
    }

    #[test]
    fn request_file_named_by_the_prompt_is_checked() {
        let tmp = TempDir::new("file");
        let dir = &tmp.0;
        let complete = dir.join("brief-complete.md");
        std::fs::write(&complete, COMPLETE).unwrap();
        assert!(check(&pointer(&complete)).is_empty());

        let partial = dir.join("brief-partial.md");
        std::fs::write(
            &partial,
            COMPLETE.replace("変える範囲: src/、GitHub の issue（作成と追記）\n", ""),
        )
        .unwrap();
        let findings = check(&pointer(&partial));
        let reason = deny_reason(&findings);
        assert!(reason.contains("欠けた欄: 変える範囲"), "{reason}");
        assert!(reason.contains(&partial.display().to_string()), "{reason}");
    }

    #[test]
    fn request_file_in_backquotes_is_read() {
        let tmp = TempDir::new("backquote");
        let dir = &tmp.0;
        let path = dir.join("brief.md");
        std::fs::write(&path, COMPLETE).unwrap();
        let prompt = format!(
            "依頼文は `{}` にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。",
            path.display()
        );
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn missing_request_file_is_denied_with_its_path() {
        let tmp = TempDir::new("absent");
        let dir = &tmp.0;
        let path = dir.join("no-such-brief.md");
        let findings = check(&pointer(&path));
        let reason = deny_reason(&findings);
        assert!(reason.contains(&path.display().to_string()), "{reason}");
        assert!(reason.contains("読めません"), "{reason}");
    }

    #[test]
    fn inline_request_citing_another_brief_is_judged_by_the_prompt() {
        // 依頼のファイルを指すのは 1 行目の句だけ。前提の欄で別の依頼文に触れても、prompt を判定する
        let prompt = COMPLETE.replace(
            "- y は z（docs/a.md）\n",
            "- 前の依頼文は /nonexistent/brief-old.md にある（読んだ）\n",
        );
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn request_file_in_corner_brackets_is_read() {
        let tmp = TempDir::new("brackets");
        let path = tmp.0.join("brief.md");
        std::fs::write(&path, COMPLETE).unwrap();
        let prompt = format!(
            "依頼文は「{}」にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。",
            path.display()
        );
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn quoted_request_file_under_a_directory_with_spaces_is_read() {
        // Windows のユーザー名には空白が入りうる（C:\Users\Taro Yamada\...）。囲んだパスは閉じる記号までを取り、
        // 内側の前後の空白は取り除く
        let tmp = TempDir::new("spaces");
        let dir = tmp.0.join("Taro Yamada");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("my brief.md");
        std::fs::write(&path, COMPLETE).unwrap();
        for quoted in [
            format!("`{}`", path.display()),
            format!("「{}」", path.display()),
            format!("` {} `", path.display()),
        ] {
            let prompt = format!(
                "依頼文は {quoted} にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。"
            );
            assert!(check(&prompt).is_empty(), "{quoted}");
        }
    }

    #[test]
    fn missing_quoted_request_file_with_spaces_is_denied_with_its_whole_path() {
        let path = "/nonexistent/Taro Yamada/brief.md";
        for quoted in [format!("`{path}`"), format!("「{path}」")] {
            let prompt = format!(
                "依頼文は {quoted} にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。"
            );
            let findings = check(&prompt);
            let reason = deny_reason(&findings);
            assert!(reason.contains(&format!("ファイル {path} を")), "{reason}");
        }
    }

    #[test]
    fn unquoted_path_ends_at_whitespace_and_does_not_take_the_text_after_it() {
        // 囲まないパスは空白で切る。後の本文の「にある」まで取り込んで、書いていないパスで止めない
        for first in [
            "依頼文は /tmp/brief.md（手順は ~/.claude/skills/delegate/references/requesting.md にある）。/delegate を呼ぶ。",
            "依頼文は /tmp/a.md と /tmp/b.md にある。/delegate を呼ぶ。",
        ] {
            let prompt = format!("{first}\n{COMPLETE}");
            assert!(check(&prompt).is_empty(), "{first}");
        }
    }

    #[test]
    fn unreadable_pointer_on_the_first_line_is_denied_with_how_to_quote_it() {
        // 句として読めない 1 行目（空白を含む囲まないパス、閉じ忘れた囲み）で、prompt の側の欄が欠けていれば、
        // 欄を prompt に追加するよう示さず、句の修正方法を示して止める
        for first in [
            "依頼文は /nonexistent/Taro Yamada/brief.md にある。",
            "依頼文は `/nonexistent/brief.md にある。",
        ] {
            let prompt =
                format!("{first}最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。");
            let findings = check(&prompt);
            let reason = deny_reason(&findings);
            assert!(reason.contains("パスを読み取れません"), "{first}: {reason}");
            assert!(reason.contains("囲み"), "{first}: {reason}");
        }
    }

    #[test]
    fn unreadable_request_file_is_denied_with_how_to_quote_it() {
        let prompt = "依頼文は /nonexistent/brief.md にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。";
        let findings = check(prompt);
        let reason = deny_reason(&findings);
        assert!(reason.contains("空白を含むパスは"), "{reason}");
    }

    #[test]
    fn request_file_given_by_a_relative_path_is_denied_with_the_fix() {
        let prompt = "依頼文は ~/brief.md にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。";
        let findings = check(prompt);
        let reason = deny_reason(&findings);
        assert!(reason.contains("~/brief.md"), "{reason}");
        assert!(reason.contains("絶対パス"), "{reason}");
    }

    #[test]
    fn request_file_that_is_not_a_regular_file_is_denied_without_reading() {
        let tmp = TempDir::new("dir");
        let prompt = format!(
            "依頼文は `{}` にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。",
            tmp.0.display()
        );
        let findings = check(&prompt);
        assert!(deny_reason(&findings).contains("読めません"));
    }

    #[test]
    fn windows_drive_path_is_read_as_the_request_file() {
        // Windows の Claude Code が書く依頼のパス。Linux では絶対パスでないと示し、Windows では読みに行く
        for path in [r"C:\nonexistent\brief.md", "C:/nonexistent/brief.md"] {
            let prompt = format!(
                "依頼文は {path} にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。"
            );
            let findings = check(&prompt);
            let reason = deny_reason(&findings);
            assert!(reason.contains(path), "{path}: {reason}");
            assert_eq!(
                reason.contains("絶対パスではありません"),
                cfg!(unix),
                "{path}: {reason}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_drive_path_is_read_as_the_request_file() {
        let tmp = TempDir::new("msys");
        let complete = tmp.0.join("brief.md");
        std::fs::write(&complete, COMPLETE).unwrap();
        let prompt = format!(
            "依頼文は `{}` にある。最初にそれを Read で読み、冒頭の指示どおり /delegate を呼ぶ。",
            crate::shell::to_msys(&complete)
        );
        assert!(check(&prompt).is_empty());
    }

    #[test]
    fn inline_request_saying_it_is_below_is_judged_by_the_prompt() {
        // 「依頼文は下にある」はパスでないので、ファイルを指す句と見なさない
        let prompt = format!("依頼文は下にある。{COMPLETE}");
        assert!(check(&prompt).is_empty());
    }

    /// COMPLETE の「変える範囲」の欄を scope に替える
    fn with_scope(scope: &str) -> String {
        COMPLETE.replace("変える範囲: src/、GitHub の issue（作成と追記）\n", scope)
    }

    #[test]
    fn scope_without_issue_is_denied_with_the_fix() {
        let findings = check(&with_scope("変える範囲: src/\n"));
        let reason = deny_reason(&findings);
        assert!(reason.contains("「変える範囲」の欄"), "{reason}");
        assert!(reason.contains("issue"), "{reason}");
        assert!(reason.contains("修正方法"), "{reason}");
    }

    #[test]
    fn scope_naming_where_issues_go_passes() {
        for scope in [
            "変える範囲: src/、docs/issues/\n",
            "変える範囲: src/、GitHub の Issue\n",
            "変える範囲:\n- src/\n- issue の作成と追記\n",
            "変える範囲（ファイル）: src/\n- ISSUE も\n",
            "変える範囲（issue の作成と追記を含む）: src/\n",
        ] {
            assert!(check(&with_scope(scope)).is_empty(), "{scope}");
        }
    }

    #[test]
    fn issue_outside_the_scope_field_does_not_count() {
        // 「変える範囲」の欄は、その見出しから次の欄の見出しまで。ほかの欄の issue の語は数えない
        let prompt = COMPLETE
            .replace(
                "何をするか: x を直す\n",
                "何をするか: issue #12 の x を直す\n",
            )
            .replace("変える範囲: src/、GitHub の issue（作成と追記）\n", "")
            .replace(
                "完成の形: テストが通る\n",
                "変える範囲: src/\n完成の形: issue #12 が閉じる\n",
            );
        let findings = check(&prompt);
        assert!(deny_reason(&findings).contains("「変える範囲」の欄"));
    }

    #[test]
    fn missing_fields_and_scope_without_issue_are_both_reported() {
        let prompt = with_scope("変える範囲: src/\n").replace("完成の形: テストが通る\n", "");
        let findings = check(&prompt);
        assert_eq!(findings.len(), 2);
    }

    fn with_description(description: &str) -> Vec<Finding> {
        check_agent(serde_json::json!({ "prompt": COMPLETE, "description": description }))
    }

    #[test]
    fn description_without_a_model_name_at_the_head_is_denied_with_the_fix() {
        for description in [
            "d",
            "履歴の書き換えツールの PR",
            "修正: x",
            "Fix bug: x",
            ": x",
        ] {
            let findings = with_description(description);
            let reason = deny_reason(&findings);
            assert!(reason.contains("description"), "{description}: {reason}");
            assert!(reason.contains("モデル名"), "{description}: {reason}");
            assert!(reason.contains("修正方法"), "{description}: {reason}");
        }
    }

    #[test]
    fn description_starting_with_a_model_name_passes() {
        for description in [
            "Opus: 履歴の書き換えツールの PR",
            "Sonnet 4.6: x",
            "Opus 5.5: x",
            "fable：x",
        ] {
            assert!(with_description(description).is_empty(), "{description}");
        }
    }

    #[test]
    fn description_must_name_the_model_passed_to_the_agent() {
        let denied = check_agent(serde_json::json!({
            "prompt": COMPLETE, "description": "Opus: x", "model": "sonnet",
        }));
        assert!(deny_reason(&denied).contains("sonnet"));
        assert!(
            check_agent(serde_json::json!({
                "prompt": COMPLETE, "description": "Sonnet 4.6: x", "model": "sonnet",
            }))
            .is_empty()
        );
        // fork は model を無視して親のモデルで走るので、親のモデル名を書く
        assert!(
            check_agent(serde_json::json!({
                "prompt": COMPLETE, "description": "Opus: x", "model": "sonnet",
                "subagent_type": "fork",
            }))
            .is_empty()
        );
    }

    #[test]
    fn description_of_agents_that_do_not_call_delegate_is_not_checked() {
        assert!(
            check_agent(serde_json::json!({
                "prompt": "/code-review high /home/u/repo-feat-x", "description": "d",
            }))
            .is_empty()
        );
    }

    #[test]
    fn unreadable_pointer_and_description_without_a_model_are_reported_together() {
        // 1 回の呼び直しで両方を直せるよう、句の誤りと description の誤りを一緒に示す
        let findings = check_agent(serde_json::json!({
            "prompt": "依頼文は /nonexistent/Taro Yamada/brief.md にある。最初に /delegate を呼ぶ。",
            "description": "d",
        }));
        assert_eq!(findings.len(), 2);
    }

    #[test]
    fn unreadable_request_file_and_description_without_a_model_are_reported_together() {
        let findings = check_agent(serde_json::json!({
            "prompt": "依頼文は /nonexistent/brief.md にある。最初に /delegate を呼ぶ。",
            "description": "d",
        }));
        assert_eq!(findings.len(), 2);
    }
}
