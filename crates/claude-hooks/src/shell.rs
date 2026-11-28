//! Bash ツールのコマンド文字列の構文解析（tree-sitter-bash）
//!
//! 旧 bash hook が正規表現とヒアドキュメントのマスクで近似していたことを、AST で決定的に行う:
//! - `heredoc_body` はデータなので配下のコマンドを探さない（本文に書かれたコマンド例に反応しない）
//! - クォート・コマンド置換はノード種別で分かる（`"a << b"` はヒアドキュメントではない、
//!   `-m "git add -A"` はコマンドではない）
//! - `git -C <dir>` や先行する `cd <dir>` は AST 上の位置で判定する
//!
//! コマンドは解析のときに一度だけ読み、規則はそれを共有する:
//! - コマンドを包むもの（env、command、exec、nohup、time、nice、timeout、setsid、stdbuf、ionice、sudo、xargs、flock、
//!   chrt、taskset、watch、script、ssh、`bash [opts] <script>`）はほどき、中のコマンドと、前置きの代入やラッパーが
//!   変える環境変数・ディレクトリを `Cmd` に持たせる（unwrap.rs）
//! - sh -c で実行する文字列（`bash -c '…'`、`eval`、`watch`、`ssh <接続先> …`）は、同じ構文解析を再帰的に当て、
//!   中のコマンドを `commands()` に含める。深さの上限は `MAX_DEPTH`（ADR-0025）
//! - 実行するプログラムを決められないコマンド（`$CMD`、`source`、`bash -s`）は `Cmd::opaque` にし、
//!   `runs_program` が止める側に倒す
//! - git のグローバルオプション（`-C`、`-c`、`--config-env`）は `Cmd` を作るときに読む。サブコマンドの引数は
//!   git_args.rs で、値を取るオプションの値をオプションと取り違えずに読む
//!
//! 展開（`$VAR`、`$(…)`）は行わず原文のまま扱う。bash 版と同じ

use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser, Tree};

use crate::git_args::{GitInvocation, parse_invocation};
use crate::unwrap::{EnvChange, basename, unwrap};

/// hook のエスケープ（`ALLOW_…=<理由>`）の読み取り（ADR-0023）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escape {
    /// 代入が無い
    Absent,
    /// 代入はあるが、値が理由として短い（`1`、`true`、`force` など）
    Short,
    /// 値に展開（`$VAR`、`$(…)`）や ANSI-C 文字列（`$'…'`）が含まれ、展開を除いた字面だけでは理由として短い。
    /// Short と同じく理由を求める。git の hook のように展開後の値しか見えない層には、この区別が要る
    Expanded,
    /// 理由つき
    Given,
}

/// 理由の幅。空白（Unicode の White_Space。全角空白、NBSP を含む）とバックスラッシュを除き、ASCII は 1、それ以外
/// （日本語など）は 2 と数える。表示幅に近いが、`unicode-width` のような依存は足さず ASCII か否かだけで決める。
/// `force` / `allow`（5）は弾き、日本語 3 文字（6）から通す。中身は検査しない（品質のゲートではなく、boolean 的な
/// 値を弾くため。ADR-0023）。git hook の scan-secrets（crate::git_hook）も同じ幅で数える
pub(crate) fn reason_width(value: &str) -> usize {
    value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\\')
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum()
}

/// 展開（`$VAR`、`$(…)`、`<(…)`、`$((…))`）か ANSI-C 文字列（`$'…'`）か。字面と渡る値が違うので、
/// 理由の幅には数えない
fn is_expansion(node: Node) -> bool {
    matches!(
        node.kind(),
        "simple_expansion"
            | "expansion"
            | "command_substitution"
            | "process_substitution"
            | "arithmetic_expansion"
            | "ansi_c_string"
    )
}

/// コマンドを含みうる置換（`$(…)`、`<(…)`、`` `…` ``）か
fn is_substitution(node: Node) -> bool {
    matches!(node.kind(), "command_substitution" | "process_substitution")
}

fn contains_expansion(node: Node) -> bool {
    if is_expansion(node) {
        return true;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor).any(contains_expansion)
}

/// 複数の代入があるときの優先順位。値が記録に残らないもの（Expanded）、短いもの（Short）、理由つき、無し、の順に
/// 強い（後ろの代入で上書きして通せない）
fn rank(esc: Escape) -> u8 {
    match esc {
        Escape::Absent => 0,
        Escape::Given => 1,
        Escape::Short => 2,
        Escape::Expanded => 3,
    }
}

pub(crate) const REASON_MIN_WIDTH: usize = 6;

/// `bash -c '…'` のような文字列を再帰的に解析する深さの上限（ADR-0025）。超えた文字列は読まず、
/// そのコマンドを [`Cmd::opaque`] にする（通す側ではなく止める側に倒す）
const MAX_DEPTH: usize = 5;

pub struct Shell {
    src: String,
    tree: Tree,
    /// 全コマンド（文書順）。parse のときに一度だけ読む。`bash -c` などの文字列の中のコマンドも、その位置に含む
    cmds: Vec<Cmd>,
    /// 単純コマンドに掛からない出力と入力のリダイレクト（[`Shell::compound_redirect`]）。文字列の中のものも含む。
    /// 文字列の中のものはその文字列のコマンドを読むときに足すので、文書順ではない（[`Shell::writers`] が並べる）
    compound_writes: Vec<Cmd>,
    /// `bash -c` などの文字列を解析した内側のシェル。コマンドは `cmds` に移してある。代入・unset・エスケープの
    /// 走査に使い、スコープにノード ID を使うので木を生かしておく
    inner: Vec<Shell>,
}

/// コマンドの引数 1 つ
#[derive(Debug, Clone)]
pub struct Arg {
    /// クォートを外した値（展開はしない）
    pub text: String,
    /// ノードの原文。`"$(cat <<EOF …)"` のように入れ子のヒアドキュメント本文も含む
    pub raw: String,
    /// 値を、字面の部分とシェルが展開する部分に分けたもの（つなぐと `text` の字面と展開の並び）
    pub pieces: Vec<Piece>,
}

/// 引数の値の一部
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// 字面（クォートとエスケープを外したもの）
    Lit(String),
    /// `$NAME` か `${NAME}`（演算子の無い名前の展開）
    Var(String),
    /// ほかの展開（`$(…)`、`${NAME:-x}`、`$1`、`$'…'` など）。値は字面からは決まらない
    Other,
}

/// 引数の値を、同じ呼び出しで字面のまま決まる変数で展開した結果
#[derive(Debug, PartialEq)]
pub enum Expanded {
    /// 値が決まる
    Known(String),
    /// 値が決まらない展開を含む。値は、最後の決まらない展開より後ろの字面で終わる
    Tail(String),
}

impl Arg {
    /// `vars` の値で `$NAME` / `${NAME}` を展開する。`vars` に無い名前とほかの展開は決まらない
    pub fn expand(&self, vars: &std::collections::HashMap<String, String>) -> Expanded {
        let mut value = String::new();
        let mut known = true;
        for piece in &self.pieces {
            match piece {
                Piece::Lit(s) => value.push_str(s),
                Piece::Var(name) if vars.contains_key(name) => value.push_str(&vars[name]),
                Piece::Var(_) | Piece::Other => {
                    known = false;
                    value.clear();
                }
            }
        }
        if known {
            Expanded::Known(value)
        } else {
            Expanded::Tail(value)
        }
    }
}

/// 単純コマンド 1 つ（`command` ノード）。ラッパー（env など）はほどいてある
#[derive(Debug, Clone, Default)]
pub struct Cmd {
    pub name: String,
    pub args: Vec<Arg>,
    /// コマンド先頭のバイト位置（文書順の比較に使う）
    pub start: usize,
    /// 引数に構文エラーがある、または直後に解析できない断片（閉じていないクォート等）が続く
    pub has_error: bool,
    /// 属するシェルのスコープ（外側から順に、`$(…)` / `(…)` / `<(…)` と、`bash -c` などの文字列のノード ID）。
    /// トップレベルは空。これらの中で実行した `cd` は親のカレントディレクトリを変えない。前の `cd` が効くのは、
    /// その `cd` のスコープがこのスコープの前置きのとき（同じか、外側）
    pub scope: Vec<usize>,
    /// 実行するプログラムを文字列から決められない: 名前の basename が展開（`$CMD`、`$(which x)`）、標準入力や
    /// ファイルからコマンドを読む（`bash -s`、`source`。unwrap.rs）、文字列の入れ子が深さの上限を超えた
    pub opaque: bool,
    /// sh -c の文字列を実行するなら、その文字列のスコープの ID（中のコマンドの `scope` に、このコマンドの
    /// `scope` の次の要素として入る）。`target_dir` が、このコマンドの `dirs` を中のコマンドに当てるのに使う
    pub spawns: Option<usize>,
    /// このコマンドだけに効く環境変数の変更を順に（前置きの `NAME=value` と、包んだ `env` の `NAME=value` /
    /// `-u NAME` / `-i`、`exec -c`）
    pub env: Vec<EnvChange>,
    /// ほどいたラッパーの、書いたままの名前（外側から順に）
    pub wrappers: Vec<String>,
    /// 包んだ `env -C <dir>` の行き先（順に、前のものからの相対）
    pub dirs: Vec<String>,
    /// 包んだ `sudo -i` の対象の利用者のホームの書き方（unwrap.rs）
    pub login_home: Option<String>,
    /// 包んだ `ssh` の接続先の書き方（unwrap.rs）
    pub remote: Option<String>,
    /// 包んだ `taskset` が 1 つの CPU に限る（unwrap.rs）
    pub pinned_to_one_cpu: bool,
    /// git のコマンドなら、グローバルオプションの読み取り
    pub git: Option<GitInvocation>,
    /// 標準入力に渡すヒアドキュメント（`<<EOF` / `<<-EOF`）。本文を決められないものは None
    pub stdin_heredoc: Option<Heredoc>,
    /// 出力のリダイレクトの書き先（`>`、`>>`、`>|`、`&>`、`&>>`）
    pub writes: Vec<Arg>,
    /// 入力のリダイレクトの読み元（`<`）
    pub reads: Vec<Arg>,
    /// パイプラインの後ろのステージのコマンドの名前（書いたまま。順に）。パイプの途中でなければ空
    pub piped_into: Vec<String>,
}

/// 原文の範囲のバックスラッシュを、bash がどこで読むか（[`Shell::literal_at`]）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    /// 二重引用符の文字列の地の文（展開とコマンド置換の外）
    DoubleQuoted,
    /// ヒアドキュメントの本文の地の文（展開とコマンド置換の外。区切りを引用したかは見ない）。値は木の本文の範囲
    HeredocBody(std::ops::Range<usize>),
    /// そのほか（引用符の外、単引用符、`$'…'`、展開とコマンド置換の中、コメント）と、木に構文の誤りがあるとき
    Other,
}

/// ヒアドキュメント 1 つ
#[derive(Debug, Clone, PartialEq)]
pub struct Heredoc {
    /// 本文（各行の末尾の改行を含む。`<<-` は行の先頭のタブを外す）
    pub body: String,
    /// 区切りをクォートしたか（`'EOF'`、`"EOF"`、`\EOF`。本文を展開しない）
    pub quoted: bool,
    /// 区切り（クォートを外したもの）
    pub delim: String,
}

/// ヒアドキュメント 1 つと、原文の中のその位置
pub struct HeredocSpan<'a> {
    pub heredoc: Heredoc,
    /// 演算子のある行（改行を除く）
    pub line: &'a str,
    /// 閉じの行（区切りだけの行）より後の原文
    pub rest: &'a str,
}

impl Shell {
    pub fn parse(src: &str) -> Shell {
        Shell::parse_at(src, 0, &[])
    }

    /// `depth` は文字列の入れ子の深さ（トップレベルは 0）。`expanded` は、この文字列を渡す外側のシェルが
    /// 展開する置換（`bash -c "… $(date)"` の `$(date)`）の原文。外側で読むので、ここでは読まない
    fn parse_at(src: &str, depth: usize, expanded: &[String]) -> Shell {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_bash::LANGUAGE.into())
            .expect("tree-sitter-bash grammar");
        let tree = parser
            .parse(src, None)
            .expect("tree-sitter parse never fails");
        let mut shell = Shell {
            src: src.to_string(),
            tree,
            cmds: Vec::new(),
            compound_writes: Vec::new(),
            inner: Vec::new(),
        };
        let collected = shell.collect_commands(depth, expanded);
        shell.cmds = collected.cmds;
        shell.compound_writes = collected.compound_writes;
        shell.inner = collected.inner;
        shell
    }

    /// 解析した原文。[`Shell::heredocs`] のうち、トップレベルのもの（`bash -c` などの文字列の中のものでない）の
    /// `line` と `rest` は、この文字列の中を指す
    pub fn src(&self) -> &str {
        &self.src
    }

    /// 木の中のヒアドキュメント（`heredoc_redirect`）の数。本文の中のものも数える（[`Shell::heredocs`] は数えない）
    pub fn heredoc_redirect_count(&self) -> usize {
        // 再帰しない（長い `a && b && …` は木が深く、Windows の主スレッドのスタックを使い切りうる）
        let mut cursor = self.tree.root_node().walk();
        let mut count = 0;
        loop {
            count += usize::from(cursor.node().kind() == "heredoc_redirect");
            if cursor.goto_first_child() || cursor.goto_next_sibling() {
                continue;
            }
            loop {
                if !cursor.goto_parent() {
                    return count;
                }
                if cursor.goto_next_sibling() {
                    break;
                }
            }
        }
    }

    /// 原文の range を含む最も小さいノードから、そこを bash がどこで読むかを決める。木に構文の誤りがあれば
    /// [`Literal::Other`]（誤りから立て直した木は、引用の範囲を誤りうる）
    pub fn literal_at(&self, range: std::ops::Range<usize>) -> Literal {
        let root = self.tree.root_node();
        if root.has_error() {
            return Literal::Other;
        }
        let Some(node) = root.descendant_for_byte_range(range.start, range.end) else {
            return Literal::Other;
        };
        match (node.kind(), node.parent().map(|p| p.kind())) {
            ("string_content", Some("string")) => Literal::DoubleQuoted,
            ("heredoc_body", _) => Literal::HeredocBody(node.byte_range()),
            ("heredoc_content", Some("heredoc_body")) => {
                Literal::HeredocBody(node.parent().map_or(node.byte_range(), |p| p.byte_range()))
            }
            _ => Literal::Other,
        }
    }

    fn text(&self, node: Node) -> &str {
        &self.src[node.byte_range()]
    }

    /// `heredoc_redirect` の本文。本文は演算子のある行の次の行から、区切りだけの行の前まで（bash と同じ）。
    /// 木の `heredoc_body` は使わない: tree-sitter-bash は `<<-` の最初の行のタブや、区切りの後に続けた
    /// `; echo` の扱いを誤り、本文の範囲がずれる。同じ行のもっと前にヒアドキュメント（らしい `<<`）があると、
    /// 本文はその後に続くので決めない（here string の `<<<` は行を読まないので数えない）。区切りの行が無いものも決めない
    fn heredoc(&self, redirect: Node) -> Option<Heredoc> {
        self.heredoc_span(redirect).map(|span| span.heredoc)
    }

    fn heredoc_span(&self, redirect: Node) -> Option<HeredocSpan<'_>> {
        let dash = redirect.child(0)?.kind() == "<<-";
        let mut cursor = redirect.walk();
        let start = redirect
            .children(&mut cursor)
            .find(|c| c.kind() == "heredoc_start")?;
        let head = self.text(start);
        let quoted = head.contains(['\'', '"', '\\']);
        let delim: String = head
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        if delim.is_empty() {
            return None;
        }
        let line_start = self.src[..redirect.start_byte()]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        if self.src[line_start..redirect.start_byte()]
            .replace("<<<", "")
            .contains("<<")
        {
            return None;
        }
        let line_end = self.src[start.end_byte()..].find('\n')? + start.end_byte();
        let mut at = line_end + 1;
        let mut body = String::new();
        for raw in self.src[at..].split('\n') {
            at += raw.len() + 1;
            let line = if dash {
                raw.trim_start_matches('\t')
            } else {
                raw
            };
            if line == delim {
                return Some(HeredocSpan {
                    heredoc: Heredoc {
                        body,
                        quoted,
                        delim,
                    },
                    line: &self.src[line_start..line_end],
                    rest: self.src.get(at..).unwrap_or(""),
                });
            }
            body.push_str(line);
            body.push('\n');
        }
        None
    }

    /// 本文を決められるヒアドキュメント（本文の範囲は [`Shell::heredoc`] と同じ）。コマンド文字列のものを文書順に、
    /// 続けて `bash -c` などの文字列の中のもの（`line` と `rest` はその文字列の中）
    pub fn heredocs(&self) -> Vec<HeredocSpan<'_>> {
        let mut found = Vec::new();
        self.walk(self.tree.root_node(), &mut |n| {
            if n.kind() == "heredoc_redirect"
                && let Some(span) = self.heredoc_span(n)
            {
                found.push(span);
            }
        });
        found.extend(self.inner.iter().flat_map(Shell::heredocs));
        found
    }

    /// 原文の `from..to` から、その中にあるリダイレクトのノードの原文を除き、前後の空白を外したもの
    fn gap_without(&self, from: usize, to: usize, redirects: &[Node]) -> String {
        let mut out = String::new();
        let mut at = from;
        let mut inside: Vec<&Node> = redirects
            .iter()
            .filter(|r| r.start_byte() >= from && r.end_byte() <= to)
            .collect();
        inside.sort_by_key(|r| r.start_byte());
        for r in inside {
            out.push_str(&self.src[at..r.start_byte()]);
            at = r.end_byte();
        }
        out.push_str(&self.src[at..to]);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// 出力のリダイレクト（`>`、`>>`、`>|`、`&>`、`&>>`、`>& file`）の書き先。入力（`<`）と fd の複製（`2>&1`）は None
    fn write_target(&self, redirect: Node) -> Option<Arg> {
        let dest = redirect.child_by_field_name("destination")?;
        let mut cursor = redirect.walk();
        let op = redirect
            .children(&mut cursor)
            .find(|c| !c.is_named())?
            .kind();
        let writes = matches!(op, ">" | ">>" | ">|" | "&>" | "&>>")
            || (op == ">&" && dest.kind() != "number");
        writes.then(|| self.unquote(dest))
    }

    /// 入力のリダイレクト（`<`）の読み元。`<&` は記述子の複製、`<<<` と `<<` は file_redirect ではない
    fn read_targets(&self, redirects: &[Node]) -> Vec<Arg> {
        redirects
            .iter()
            .filter(|r| r.kind() == "file_redirect")
            .filter_map(|r| {
                let dest = r.child_by_field_name("destination")?;
                let mut cursor = r.walk();
                let op = r.children(&mut cursor).find(|c| !c.is_named())?.kind();
                (op == "<").then(|| self.unquote(dest))
            })
            .collect()
    }

    /// `heredoc_body` を除く全ノードを文書順（先行順）で走査する
    fn walk(&self, node: Node, visit: &mut dyn FnMut(Node)) {
        if node.kind() == "heredoc_body" {
            return;
        }
        visit(node);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk(child, visit);
        }
    }

    /// 繰り返し（`for`、`while`、`until`、`select`）か関数の定義が、文字列の中のシェルを含めてどこかにあるか（中の
    /// コマンドが何度走るかは字面から決まらない。関数は何度でも呼べる）
    pub fn may_repeat(&self) -> bool {
        let mut found = false;
        self.walk(self.tree.root_node(), &mut |n| {
            found |= matches!(
                n.kind(),
                "for_statement"
                    | "c_style_for_statement"
                    | "while_statement"
                    | "function_definition"
            );
        });
        found || self.inner.iter().any(Shell::may_repeat)
    }

    /// 全コマンドを文書順で返す（コマンド置換・サブシェル・ERROR 配下も含む）
    pub fn commands(&self) -> &[Cmd] {
        &self.cmds
    }

    /// 書き込み先か読み元を持ちうるもの（文書順）: 全コマンドと、単純コマンドに掛からない出力と入力のリダイレクト
    /// （`{ …; } > f`、`( … ) > f`、`if … fi > f`、`> f` など）。後者は `writes` と `reads` だけを持ち、名前は複合文の始まりと
    /// 終わりの語（[`Shell::compound_redirect`]）。位置とスコープは複合文の外側のシェルのもので、
    /// [`Shell::target_dir`] が行き先を、[`Cmd::runs_before`] が前後を決める。[`Shell::commands`] には含めない
    /// （プログラムを実行しない）
    pub fn writers(&self) -> Vec<&Cmd> {
        let mut all: Vec<&Cmd> = self.cmds.iter().chain(&self.compound_writes).collect();
        all.sort_by_key(|c| c.start);
        all
    }

    /// `cmd` より前に走る、`cmd` と同じか外側のスコープのコマンド（文書順）。前のコマンドの `$(…)` の中のもの、
    /// `cmd` を文字列で実行するラッパー（`bash -c` や `ssh`）、カレントディレクトリを変えるだけの `cd` は除く
    pub fn commands_before<'a>(&'a self, cmd: &'a Cmd) -> impl Iterator<Item = &'a Cmd> {
        self.cmds.iter().filter(move |c| precedes(c, cmd))
    }

    /// `cmd` より前に走るもの（[`Shell::writers`] のうち、[`Shell::commands_before`] と同じ条件のもの）のうち、
    /// `path` を引数に取るか、出力のリダイレクトで書くもの（最初のもの）。引数とリダイレクトの先は、[`Shell::literal_vars`] の変数を展開し、そのコマンドの
    /// 行き先（`base` から [`Shell::target_dir`]）からの相対で比べる。値の決まらない展開を含むものは、最後の
    /// 決まらない展開の後ろの字面が `/` で始まり、その後ろのパスの要素で `path` が終われば数える（`$TMP/msg.txt`。
    /// `$VERSION.txt` は `msg.txt` と比べない）。引数に取るだけで読むだけのもの（`cat`、`test -f`）も数える
    pub fn writer_before<'a>(&'a self, cmd: &'a Cmd, base: &Path, path: &Path) -> Option<&'a Cmd> {
        let home = home();
        let vars = self.literal_vars();
        self.writers()
            .into_iter()
            .filter(|c| precedes(c, cmd))
            .find(|c| {
                let dir = self.target_dir(c, base);
                c.args
                    .iter()
                    .chain(&c.writes)
                    .any(|a| match a.expand(&vars) {
                        Expanded::Known(t) => resolve(&home, &dir, &t) == path,
                        Expanded::Tail(t) => t
                            .strip_prefix('/')
                            .is_some_and(|rest| !rest.is_empty() && path.ends_with(rest)),
                    })
            })
    }

    /// 値が字面だけで 1 つに決まる変数（[`Shell::assignments`] の値が展開を含まず、同じ名前の代入がどれも同じ値）。
    /// 代入の位置とスコープは見ない（後の代入やサブシェルの中の代入も数える）。値が 2 つある名前は決まらないとする
    pub fn literal_vars(&self) -> std::collections::HashMap<String, String> {
        let mut values: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        for (name, value) in self.assignments() {
            let literal = (!value.contains(['$', '`'])).then_some(value);
            values
                .entry(name)
                .and_modify(|v| {
                    if *v != literal {
                        *v = None;
                    }
                })
                .or_insert(literal);
        }
        values
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect()
    }

    /// 全コマンドと複合文のリダイレクト（文字列の中のものを含む）と、文字列を解析した内側のシェル
    fn collect_commands(&self, depth: usize, expanded: &[String]) -> Collected {
        let mut out = Collected::default();
        self.collect_into(self.tree.root_node(), depth, expanded, &mut out);
        out
    }

    /// `heredoc_body` を除く全ノードを文書順に走査してコマンドを集める。外側のシェルが展開する置換
    /// （`expanded`。原文が同じもの）は外側で読んでいるので降りない（二重に数えない）
    fn collect_into(&self, node: Node, depth: usize, expanded: &[String], out: &mut Collected) {
        if node.kind() == "heredoc_body" {
            return;
        }
        if is_substitution(node) && expanded.iter().any(|e| e == self.text(node)) {
            return;
        }
        if node.kind() == "command"
            && let Some(collected) = self.command(node, depth)
        {
            out.cmds.extend(collected.cmds);
            out.compound_writes.extend(collected.compound_writes);
            out.inner.extend(collected.inner);
        }
        if node.kind() == "redirected_statement"
            && let Some(c) = self.compound_redirect(node)
        {
            out.compound_writes.push(c);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.collect_into(child, depth, expanded, out);
        }
    }

    /// `command` ノードのコマンドと、それが sh -c で実行する文字列の中のコマンド（文書順）と複合文のリダイレクト。
    /// 文字列を解析した内側のシェルも返す
    fn command(&self, node: Node, depth: usize) -> Option<Collected> {
        let name_node = node.child_by_field_name("name")?;
        let name = match name_node.child(0) {
            Some(inner) => self.unquote(inner).text,
            None => self.text(name_node).to_string(),
        };
        let mut args = Vec::new();
        let mut cursor = node.walk();
        for child in node.children_by_field_name("argument", &mut cursor) {
            args.push(self.unquote(child));
        }
        // 前置きのリダイレクト（`> f echo x`、`x=1 > f`）と here string（`cat <<< x`）は command の子
        let mut cursor = node.walk();
        let mut redirects: Vec<Node> = node
            .children_by_field_name("redirect", &mut cursor)
            .collect();
        redirects.extend(statement_redirects(node));
        let heredocs: Vec<Node> = redirects
            .iter()
            .copied()
            .filter(|r| r.kind() == "heredoc_redirect")
            .collect();
        // tree-sitter-bash は `<<` か、その前のリダイレクトの直前の 1 語の `-`（`cat - <<EOF`、
        // `git commit -F - 2>&1 <<EOF`）を木に入れない。コマンドの終わりからヒアドキュメントの演算子までの原文が、
        // 間のリダイレクトを除いて `-` だけなら、引数に戻す
        if let Some(first) = heredocs.iter().min_by_key(|r| r.start_byte())
            && first.start_byte() >= node.end_byte()
            && self.gap_without(node.end_byte(), first.start_byte(), &redirects) == "-"
        {
            args.push(Arg {
                text: "-".to_string(),
                raw: "-".to_string(),
                pieces: vec![Piece::Lit("-".to_string())],
            });
        }
        let stdin_heredoc = match heredocs.as_slice() {
            [one] => self.heredoc(*one),
            _ => None,
        };
        let writes = self.write_targets(&redirects);
        let trailing_error = node.next_sibling().is_some_and(|n| n.kind() == "ERROR");
        let scope = scope_of(node);
        let mut env = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "variable_assignment"
                && let Some(var) = child.child_by_field_name("name")
            {
                let value = child
                    .child_by_field_name("value")
                    .map(|v| self.unquote(v).text)
                    .unwrap_or_default();
                env.push(EnvChange::Set(self.text(var).to_string(), value));
            }
        }
        let unwrapped = unwrap(&name, &args);
        env.extend(unwrapped.env);
        let git = (basename(&unwrapped.name) == "git").then(|| parse_invocation(&unwrapped.args));
        // `$HOME/x/slurm-run.sh` は basename が字面なので決まる。`$CMD`、`~/x/$SCRIPT`、`$(which x)` は決まらない
        let opaque = unwrapped.opaque || name_has_expanded_basename(&unwrapped.name);
        let mut cmd = Cmd {
            name: unwrapped.name,
            args: unwrapped.args,
            start: node.start_byte(),
            has_error: node.has_error() || trailing_error,
            scope,
            opaque,
            spawns: None,
            env,
            dirs: unwrapped.dirs,
            login_home: unwrapped.login_home,
            remote: unwrapped.remote,
            wrappers: unwrapped.wrappers,
            pinned_to_one_cpu: unwrapped.pinned_to_one_cpu,
            git,
            stdin_heredoc,
            writes,
            reads: self.read_targets(&redirects),
            piped_into: self.later_pipeline_stages(node),
        };
        let Some(source) = unwrapped.source else {
            return Some(Collected::one(cmd));
        };
        if depth >= MAX_DEPTH {
            cmd.opaque = true;
            return Some(Collected::one(cmd));
        }
        cmd.spawns = Some(node.id());
        // 引数の中の置換（二重引用符の中の `$(…)`）は、このシェルが展開してから文字列を渡す。この走査で読むので、
        // 文字列の解析では読まない
        let mut expanded = Vec::new();
        let mut cursor = node.walk();
        for child in node.children_by_field_name("argument", &mut cursor) {
            self.walk(child, &mut |n| {
                if is_substitution(n) {
                    expanded.push(self.text(n).to_string());
                }
            });
        }
        let mut shell = Shell::parse_at(&source, depth + 1, &expanded);
        // 文字列は外側のコマンドの原文より短いので、位置は外側のコマンドの後ろ、次の外側のコマンドの前に収まる。
        // 文字列の中は 1 つのスコープ。外側の cd は効き、中の cd は外に漏れない
        let relocate = |c: &mut Cmd| {
            c.start += node.start_byte() + 1;
            c.scope = cmd
                .scope
                .iter()
                .copied()
                .chain([node.id()])
                .chain(std::mem::take(&mut c.scope))
                .collect();
        };
        let mut compound_writes = std::mem::take(&mut shell.compound_writes);
        compound_writes.iter_mut().for_each(relocate);
        let mut cmds = Vec::with_capacity(1 + shell.cmds.len());
        for mut c in std::mem::take(&mut shell.cmds) {
            relocate(&mut c);
            // 外側の環境変数の変更は、中のコマンドにも効く（ディレクトリは target_dir が、外側の `env -C` を
            // 中の `cd` より前に当てる）
            c.env = cmd.env.iter().cloned().chain(c.env).collect();
            // 文字列を実行するコマンドがパイプの途中なら、中のコマンドの終了コードもその後ろのステージに隠れる
            c.piped_into.extend(cmd.piped_into.iter().cloned());
            // 外側の taskset は、文字列で実行する中のコマンドにも効く。中に taskset があれば最も内側が効く
            if !c.wrappers.iter().any(|w| basename(w) == "taskset") {
                c.pinned_to_one_cpu = cmd.pinned_to_one_cpu;
            }
            cmds.push(c);
        }
        cmds.insert(0, cmd);
        Some(Collected {
            cmds,
            compound_writes,
            inner: vec![shell],
        })
    }

    /// 単純コマンドに掛からない `redirected_statement` の出力と入力のリダイレクトを、書き込み先と読み元だけを持つコマンドにしたもの。
    /// 複合文（`{ …; }`、`( … )`、`if`、`while` / `until`、`for`、`case`、`[[ … ]]`）、`export` などの宣言、
    /// 本体の無いもの（`> f`）で、パイプラインと並びの最後のステージのものも含む（`a | { b; } > f`）。bash は
    /// リダイレクトを複合文の前に、複合文の外側のシェルで開くので、位置は複合文の始まりで、スコープは複合文の外の
    /// もの（中の `cd`、`( … )` のスコープ、`env -C` などのラッパーは当たらない）
    fn compound_redirect(&self, node: Node) -> Option<Cmd> {
        let target = redirect_target(node);
        // 単純コマンドに掛かるものは、そのコマンドの writes が持つ（statement_redirects）
        if target.is_some_and(|t| t.kind() == "command") {
            return None;
        }
        let mut cursor = node.walk();
        let redirects: Vec<Node> = node
            .children_by_field_name("redirect", &mut cursor)
            .collect();
        let writes = self.write_targets(&redirects);
        let reads = self.read_targets(&redirects);
        if writes.is_empty() && reads.is_empty() {
            return None;
        }
        // 本体の無い `cd x && > f` の位置は、redirected_statement の始まり（並びの前の cd より後ろ）
        let at = target.unwrap_or(node);
        Some(Cmd {
            name: self.outline(at),
            // 並びの前のコマンド（`cd x && { …; } > f` の cd）より後ろ
            start: at.start_byte(),
            has_error: node.has_error(),
            scope: scope_of(node),
            writes,
            reads,
            ..Cmd::default()
        })
    }

    /// 複合文の始まりと終わりの語（`{ … }`、`while … done`）か、ほかの文の始まりの語（`export`、`>`）。ルールの文言で、
    /// 書くコマンドの名前の代わりに示す
    fn outline(&self, node: Node) -> String {
        let closed = matches!(
            node.kind(),
            "compound_statement"
                | "subshell"
                | "if_statement"
                | "while_statement"
                | "for_statement"
                | "c_style_for_statement"
                | "case_statement"
                | "test_command"
        );
        let leaf = |mut n: Node, last: bool| {
            while n.child_count() > 0 {
                let i = if last { n.child_count() - 1 } else { 0 };
                match n.child(i) {
                    Some(c) => n = c,
                    None => break,
                }
            }
            self.text(n).to_string()
        };
        let first = leaf(node, false);
        if closed {
            format!("{first} … {}", leaf(node, true))
        } else {
            first
        }
    }

    /// リダイレクトの出力の書き先。ヒアドキュメントの演算子の後ろに書いたリダイレクト（`cat <<'EOF' > msg.txt`）は、
    /// heredoc_redirect の中にある
    fn write_targets(&self, redirects: &[Node]) -> Vec<Arg> {
        let mut file_redirects: Vec<Node> = Vec::new();
        for r in redirects {
            match r.kind() {
                "file_redirect" => file_redirects.push(*r),
                "heredoc_redirect" => {
                    let mut cursor = r.walk();
                    file_redirects.extend(
                        r.children_by_field_name("redirect", &mut cursor)
                            .filter(|c| c.kind() == "file_redirect"),
                    );
                }
                _ => {}
            }
        }
        file_redirects
            .iter()
            .filter_map(|r| self.write_target(*r))
            .collect()
    }

    /// `command` ノードがパイプラインのステージなら、後ろのステージのコマンドの名前
    fn later_pipeline_stages(&self, node: Node) -> Vec<String> {
        // tree-sitter-bash は `a && b 2>&1 | tail` を `(a && b) 2>&1 | tail` と読むので、リダイレクトと
        // `&&` の連なりの最後のコマンドは、それらを包むステージとして読む
        let mut stage = node;
        while let Some(p) = stage.parent() {
            let wraps = match p.kind() {
                "redirected_statement" => true,
                "list" => p.named_child(p.named_child_count() - 1) == Some(stage),
                _ => false,
            };
            if !wraps {
                break;
            }
            stage = p;
        }
        if !stage.parent().is_some_and(|p| p.kind() == "pipeline") {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut next = stage.next_named_sibling();
        while let Some(n) = next {
            let command = if n.kind() == "redirected_statement" {
                n.child_by_field_name("body")
            } else {
                Some(n)
            };
            if let Some(name) = command
                .filter(|c| c.kind() == "command")
                .and_then(|c| c.child_by_field_name("name"))
            {
                names.push(self.text(name).to_string());
            }
            next = n.next_named_sibling();
        }
        names
    }

    /// ノードを引数として読む。クォートとバックスラッシュのエスケープを外し、展開は原文のまま残す
    pub fn unquote(&self, node: Node) -> Arg {
        let mut text = String::new();
        let mut pieces = Vec::new();
        self.read_value(node, &mut text, &mut pieces);
        Arg {
            text,
            raw: self.text(node).to_string(),
            pieces,
        }
    }

    /// [`Shell::unquote`] の本体。値の字面を `text` に、字面と展開の並びを `pieces` に足す
    fn read_value(&self, node: Node, text: &mut String, pieces: &mut Vec<Piece>) {
        let raw = self.text(node);
        match node.kind() {
            "word" => literal(text, pieces, unescape_word(raw)),
            "number" => literal(text, pieces, raw.to_string()),
            "raw_string" => literal(text, pieces, strip(raw, "'", "'")),
            "ansi_c_string" => {
                text.push_str(&strip(raw, "$'", "'"));
                pieces.push(Piece::Other);
            }
            "string" | "translated_string" => {
                // 名前のある子だけをつながない: tree-sitter-bash は引用符の中の改行（と続く空白）を extras として
                // 読み飛ばし、どの子にも含めない。最後の改行の後の空白は閉じる引用符のトークンに入る。子どうしの
                // 間と、閉じる引用符のトークンの `"` の前の字面も `string_content` と同じに読む
                let mut cursor = node.walk();
                let mut at = node
                    .child(0)
                    .map_or(node.start_byte(), |open| open.end_byte());
                let end = match node.child(node.child_count().saturating_sub(1)) {
                    Some(close) if close.kind() == "\"" && !close.is_missing() => {
                        close.end_byte() - 1
                    }
                    _ => node.end_byte(),
                };
                for child in node.named_children(&mut cursor) {
                    literal(
                        text,
                        pieces,
                        unescape_double(&self.src[at..child.start_byte()]),
                    );
                    if child.kind() == "string_content" {
                        literal(text, pieces, unescape_double(self.text(child)));
                    } else {
                        text.push_str(self.text(child));
                        pieces.push(self.expansion_piece(child));
                    }
                    at = child.end_byte();
                }
                literal(text, pieces, unescape_double(&self.src[at..end.max(at)]));
            }
            "concatenation" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    self.read_value(child, text, pieces);
                }
            }
            _ => {
                text.push_str(raw);
                pieces.push(self.expansion_piece(node));
            }
        }
    }

    /// 引用符の外か二重引用符の中の、`string_content` 以外のノード（展開か、展開を含まない字面）の値
    fn expansion_piece(&self, node: Node) -> Piece {
        let mut cursor = node.walk();
        let named: Vec<Node> = node.named_children(&mut cursor).collect();
        let name = match (node.kind(), named.as_slice()) {
            // `$NAME`。`$1`、`$@` などは special_variable_name
            ("simple_expansion", [var]) => Some(*var),
            // `${NAME}`。演算子（`${NAME:-x}`、`${#NAME}`）があれば子が増える
            ("expansion", [var]) if node.child_count() == 3 => Some(*var),
            _ => None,
        };
        match name {
            Some(var) if var.kind() == "variable_name" => Piece::Var(self.text(var).to_string()),
            _ if contains_expansion(node) => Piece::Other,
            _ => Piece::Lit(self.text(node).to_string()),
        }
    }

    /// `is_target` を満たすプログラムを実行するコマンドがあるか。実行するプログラムを決められないコマンド
    /// （[`Cmd::opaque`]）があれば、コマンド文字列のどこかに `word` が現れるときに、実行しうるものとして
    /// 止める側に倒す（`CMD=sbatch; $CMD`、`eval "$CMD"`、`source run-sbatch.sh`。ADR-0025）。引数に現れる
    /// だけの `echo sbatch` や `grep sbatch` は、決められないコマンドが無ければ対象外
    pub fn runs_program(&self, word: &str, is_target: impl Fn(&str) -> bool) -> bool {
        self.cmds.iter().any(|c| is_target(c.program()))
            || (self.cmds.iter().any(|c| c.opaque) && self.mentions(word))
    }

    /// コマンド文字列か、ほどいた文字列（エスケープを外した後の字面）のどこかに `word` が現れるか
    fn mentions(&self, word: &str) -> bool {
        self.src.contains(word) || self.inner.iter().any(|s| s.mentions(word))
    }

    /// プログラム内（文字列の中を含む）のすべての代入（`NAME=value`。値の無い `NAME=` は空の値）の名前と値
    pub fn assignments(&self) -> Vec<(String, String)> {
        let mut found = Vec::new();
        self.walk(self.tree.root_node(), &mut |n| {
            if n.kind() == "variable_assignment" {
                let var = n.child_by_field_name("name").map(|v| self.text(v));
                let val = n
                    .child_by_field_name("value")
                    .map(|v| self.unquote(v).text)
                    .unwrap_or_default();
                if let Some(var) = var {
                    found.push((var.to_string(), val));
                }
            }
        });
        found.extend(self.inner.iter().flat_map(Shell::assignments));
        found
    }

    /// `unset NAME` がプログラム内（文字列の中を含む）のどこかにあるか（unset は組み込みで、commands() には出ない）
    pub fn unsets(&self, name: &str) -> bool {
        let mut found = false;
        self.walk(self.tree.root_node(), &mut |n| {
            if n.kind() == "unset_command" {
                let mut cursor = n.walk();
                if n.named_children(&mut cursor).any(|c| self.text(c) == name) {
                    found = true;
                }
            }
        });
        found || self.inner.iter().any(|s| s.unsets(name))
    }

    /// `NAME=<値>` の代入をプログラム内から探す（hook のエスケープ指定）。値が理由として足りるかで分ける。
    /// `0` と空は付けていないものとして扱う。代入が複数あれば、短い値が 1 つでもあれば Short
    /// （後ろの代入で上書きして通せない）
    /// 値の字面のうち、展開と ANSI-C 文字列を除いた部分。記録にそのまま残る理由で、幅はこれで数える
    /// （PR 番号などは展開で足せる）
    fn literal(&self, node: Node) -> String {
        if is_expansion(node) {
            return String::new();
        }
        match node.kind() {
            "raw_string" => strip(self.text(node), "'", "'"),
            "string" | "translated_string" | "concatenation" => {
                let mut s = String::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    s.push_str(&self.literal(child));
                }
                s
            }
            _ => self.text(node).to_string(),
        }
    }

    pub fn escape(&self, name: &str) -> Escape {
        let mut found = Escape::Absent;
        self.walk(self.tree.root_node(), &mut |n| {
            if n.kind() == "variable_assignment"
                && n.child_by_field_name("name").map(|v| self.text(v)) == Some(name)
            {
                let value_node = n.child_by_field_name("value");
                let literal = value_node.map(|v| self.literal(v)).unwrap_or_default();
                let literal = literal.trim();
                let expanded = value_node.is_some_and(contains_expansion);
                let this = if !expanded && (literal.is_empty() || literal == "0") {
                    Escape::Absent
                } else if reason_width(literal) >= REASON_MIN_WIDTH {
                    Escape::Given
                } else if expanded {
                    Escape::Expanded
                } else {
                    Escape::Short
                };
                if rank(this) > rank(found) {
                    found = this;
                }
            }
        });
        // 文字列の中（`bash -c 'ALLOW_X=理由 git push'`）の代入も、同じ順位で合わせる
        for this in self.inner.iter().map(|s| s.escape(name)) {
            if rank(this) > rank(found) {
                found = this;
            }
        }
        found
    }

    /// コマンドが対象にするディレクトリ。そのコマンドより前にあり、同じか外側のシェルのスコープで実行される
    /// `cd <dir>` を順に畳み込み、包んだ `env -C <dir>` と `git -C <dir>` を順に当てる
    /// （`$(cd x && …)` や `(cd x)` の cd は親のディレクトリを変えないので見ない）
    ///
    /// `sudo -i` の中は、対象の利用者のホームの書き方（`~root`）から始まり、sudo -i が実行する文字列の中の `~`
    /// もそれを指す。`ssh` の中の
    /// コマンドは、接続先の書き方（`host:`）を返し、中の `cd` と `git -C` は当てない（接続先の `/x` や `~` は
    /// 手元のものではない）。どちらの書き方も、展開しない `cd "$VAR"` の行き先と同じく手元に実在しないパスで、
    /// ルールは既存の「ディレクトリに移れない」ときの扱いになる
    pub fn target_dir(&self, cmd: &Cmd, base: &Path) -> PathBuf {
        let mut dir = base.to_path_buf();
        let mut home = home();
        for c in &self.cmds {
            if c.start >= cmd.start {
                break;
            }
            if c.changes_dir() && cmd.scope.starts_with(&c.scope) {
                match c.args.iter().find(|a| !a.text.starts_with('-')) {
                    Some(a) => dir = resolve(&home, &dir, &a.text),
                    None => dir = home.clone(),
                }
            }
            // cmd を文字列の中に持つラッパー（`env -C x bash -c '…'`）のディレクトリは、文字列の中の cd より前に当たる
            if let Some(id) = c.spawns
                && cmd.scope.get(c.scope.len()) == Some(&id)
            {
                if let Some(remote) = &c.remote {
                    return PathBuf::from(remote);
                }
                enter(c, &home, &mut dir);
                // 文字列の中の `~` は、sudo -i が対象の利用者として実行するシェルが展開する
                if let Some(login_home) = &c.login_home {
                    home = PathBuf::from(login_home);
                }
            }
        }
        if let Some(remote) = &cmd.remote {
            return PathBuf::from(remote);
        }
        enter(cmd, &home, &mut dir);
        if let Some(git) = &cmd.git {
            for d in &git.dirs {
                dir = resolve(&home, &dir, d);
            }
        }
        dir
    }

    /// cmd が `ssh` か `sudo -i` の中で走るか（`target_dir` が手元に実在しない場所の書き方から始める）。
    /// ルールが止める理由を、移れない cd 先と取り違えずに書くのに使う
    pub fn runs_under_ssh_or_login(&self, cmd: &Cmd) -> bool {
        self.runs_under(cmd, |c| c.remote.is_some() || c.login_home.is_some())
    }

    /// cmd が `ssh` の先で走るなら、その接続先（書いたままの `[user@]host`）。`sudo -i` は同じホストなので数えない
    pub fn ssh_destination<'a>(&'a self, cmd: &'a Cmd) -> Option<&'a str> {
        let destination = |c: &'a Cmd| c.remote.as_deref().map(|r| r.trim_end_matches(':'));
        destination(cmd).or_else(|| {
            self.cmds
                .iter()
                .filter(|c| {
                    c.start < cmd.start
                        && c.spawns
                            .is_some_and(|id| cmd.scope.get(c.scope.len()) == Some(&id))
                })
                .find_map(destination)
        })
    }

    /// cmd 自身か、cmd を中で起動するコマンドが moves_away に当たるか
    fn runs_under(&self, cmd: &Cmd, moves_away: impl Fn(&Cmd) -> bool) -> bool {
        moves_away(cmd)
            || self.cmds.iter().any(|c| {
                c.start < cmd.start
                    && c.spawns
                        .is_some_and(|id| cmd.scope.get(c.scope.len()) == Some(&id))
                    && moves_away(c)
            })
    }
}

/// コマンドの外側の文に付けた、コマンドに掛かるリダイレクト（[`redirect_target`] がそのコマンドのもの）
fn statement_redirects(node: Node) -> Vec<Node> {
    let mut out = Vec::new();
    let mut cur = node;
    while let Some(p) = cur.parent() {
        if !matches!(
            p.kind(),
            "redirected_statement" | "list" | "pipeline" | "negated_command"
        ) {
            break;
        }
        if p.kind() == "redirected_statement" && redirect_target(p) == Some(node) {
            let mut cursor = p.walk();
            out.extend(p.children_by_field_name("redirect", &mut cursor));
        }
        cur = p;
    }
    out
}

/// `redirected_statement` のリダイレクトが掛かる文。tree-sitter-bash は、並び（`a && b <<EOF`）とパイプライン
/// （`a | b > f`）の後ろに書いたリダイレクトを並びとパイプラインに付けるが、bash では最後の文に掛かる。
/// `! a > f` は `a` に掛かる。本体の無いもの（`> f`）は None
fn redirect_target(stmt: Node) -> Option<Node> {
    let mut body = stmt.child_by_field_name("body")?;
    loop {
        body = match body.kind() {
            "list" | "pipeline" => body.named_child(body.named_child_count().checked_sub(1)?)?,
            "negated_command" => body.named_child(0)?,
            "redirected_statement" => body.child_by_field_name("body")?,
            _ => return Some(body),
        };
    }
}

/// `c` が `cmd` より前に走る、`cmd` と同じか外側のスコープのものか（[`Shell::commands_before`]）
fn precedes(c: &Cmd, cmd: &Cmd) -> bool {
    c.runs_before(cmd) && !c.changes_dir() && !c.spawns.is_some_and(|id| cmd.scope.contains(&id))
}

/// 集めたコマンドと複合文のリダイレクト（文書順）と、文字列を解析した内側のシェル
#[derive(Default)]
struct Collected {
    cmds: Vec<Cmd>,
    compound_writes: Vec<Cmd>,
    inner: Vec<Shell>,
}

impl Collected {
    fn one(cmd: Cmd) -> Collected {
        Collected {
            cmds: vec![cmd],
            ..Collected::default()
        }
    }
}

/// ノードの属するシェルのスコープ（[`Cmd::scope`]。この文字列の中のもの）
fn scope_of(node: Node) -> Vec<usize> {
    let mut scope = Vec::new();
    let mut p = node.parent();
    while let Some(n) = p {
        if matches!(
            n.kind(),
            "command_substitution" | "subshell" | "process_substitution"
        ) {
            scope.push(n.id());
        }
        p = n.parent();
    }
    scope.reverse();
    scope
}

fn strip(s: &str, open: &str, close: &str) -> String {
    s.strip_prefix(open)
        .and_then(|t| t.strip_suffix(close))
        .unwrap_or(s)
        .to_string()
}

/// プログラムの名前の basename に展開があるか（実行するプログラムが決まらない）。区切りの `/` は展開の外
/// （`${…}`、`$(…)`、`` `…` `` の外）のものだけ数える: `${SB:-/usr/bin/sbatch}` と `$(command -v /usr/bin/sbatch)` は
/// 決まらず、`$HOME/x/slurm-run.sh` と `${DIR}/slurm-run.sh` は決まる
fn name_has_expanded_basename(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut depth = 0usize;
    let mut in_backticks = false;
    let mut last_slash = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'$' if matches!(bytes.get(i + 1), Some(b'{' | b'(')) => {
                depth += 1;
                i += 1;
            }
            b'}' | b')' if depth > 0 => depth -= 1,
            b'`' => in_backticks = !in_backticks,
            b'/' if depth == 0 && !in_backticks => last_slash = Some(i),
            _ => {}
        }
        i += 1;
    }
    let base = match last_slash {
        Some(i) => &name[i + 1..],
        None => name,
    };
    base.contains(['$', '`'])
}

/// クォートの外のバックスラッシュを外す（`\x` は x。`\<改行>` は行の継続で、消える）。tree-sitter-bash は
/// `a\ b` を 1 つの `word` にし、文字はそのまま持つ
fn unescape_word(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\n') => {}
            Some(n) => out.push(n),
            None => out.push('\\'),
        }
    }
    out
}

/// 二重引用符の中のバックスラッシュを外す。bash が特別に扱うのは `$`、`` ` ``、`"`、`\`、改行の前だけで、
/// ほかの `\x` はそのまま残る
fn unescape_double(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(n @ ('$' | '`' | '"' | '\\')) => out.push(n),
            Some('\n') => {}
            Some(n) => {
                out.push('\\');
                out.push(n);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// bash の `~` のホーム。`HOME` を先に見るのは、bash が `~` を `HOME` で展開するため
pub(crate) fn home() -> PathBuf {
    home_from(std::env::var_os("HOME"), std::env::home_dir)
}

/// `HOME` が無いか空なら OS のホーム（Windows では `USERPROFILE`）。Git Bash の外から起動した Claude Code の hook には
/// `HOME` が無いことがあり、Git Bash は `HOME` が無ければ `USERPROFILE` をホームにする
fn home_from(
    home: Option<std::ffi::OsString>,
    os_home: impl FnOnce() -> Option<PathBuf>,
) -> PathBuf {
    home.filter(|h| !h.is_empty())
        // UTF-8 でない HOME（変換できるドライブのパスではない）は、そのまま使う
        .map(|h| match h.to_str() {
            Some(s) => PathBuf::from(native(s).as_ref()),
            None => PathBuf::from(h),
        })
        .or_else(os_home)
        .unwrap_or_default()
}

/// Git Bash（MSYS）のドライブのパス `/c/x` を `C:/x` にする。ドライブの 1 文字の後が `/` か終わりのものだけを
/// 変える。`/tmp` などの mount の下は Git for Windows の置き場で決まるので扱わない
fn msys_drive(p: &str) -> Option<String> {
    let rest = p.strip_prefix('/')?;
    let mut chars = rest.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let after = chars.as_str();
    if !(after.is_empty() || after.starts_with('/')) {
        return None;
    }
    let after = after.strip_prefix('/').unwrap_or(after);
    Some(format!("{}:/{after}", drive.to_ascii_uppercase()))
}

/// パスを、この OS で開ける形にする。Windows では Git Bash のドライブのパスを変え、ほかの OS ではそのまま
pub(crate) fn native(p: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows)
        && let Some(converted) = msys_drive(p)
    {
        return converted.into();
    }
    p.into()
}

/// テストが書く Git Bash のパス（`C:\\x` → `/c/x`）
#[cfg(all(test, windows))]
pub(crate) fn to_msys(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    let (drive, rest) = s.split_once(':').expect("ドライブのあるパス");
    format!("/{}{rest}", drive.to_ascii_lowercase())
}

/// `~` / `~/x`（`home` の下）と相対パスを解決する（存在確認はしない）。Windows では Git Bash のドライブのパス（`/c/x`）を
/// `C:/x` にする（[`native`]）
pub(crate) fn resolve(home: &Path, base: &Path, p: &str) -> PathBuf {
    if p == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = p.strip_prefix("~/") {
        return home.join(rest);
    }
    base.join(native(p).as_ref())
}

/// 字面を値と並びに足す（[`Shell::unquote`]）
fn literal(text: &mut String, pieces: &mut Vec<Piece>, s: String) {
    text.push_str(&s);
    pieces.push(Piece::Lit(s));
}

/// ラッパー（`sudo -i`、`env -C`、`sudo -D`）が中のコマンドを実行するディレクトリへ移る。`sudo -i` は対象の
/// 利用者のホームから始める（その前のラッパーの -C は unwrap.rs が除いてある）。ラッパーの引数の `~` は外側の
/// シェルが展開してから渡すので、`home` は外側のもの
fn enter(wrapped: &Cmd, home: &Path, dir: &mut PathBuf) {
    if let Some(login_home) = &wrapped.login_home {
        *dir = PathBuf::from(login_home);
    }
    for d in &wrapped.dirs {
        *dir = resolve(home, dir, d);
    }
}

impl Cmd {
    /// `cmd` より前に始まり、`cmd` と同じか外側のスコープにあるか（前のコマンドの `$(…)` の中は含まない）
    pub fn runs_before(&self, cmd: &Cmd) -> bool {
        self.start < cmd.start && cmd.scope.starts_with(&self.scope)
    }

    /// シェルの cd か。builtin / command と、先頭に修飾せずに書いた time（bash の予約語）はシェルの cd を
    /// 呼ぶ。env や /usr/bin/time など外部のラッパーは cd という外部コマンドを探して失敗し、シェルのディレクトリを
    /// 変えない。予約語は先頭でだけ予約語として読まれるので、command time は外部の time を呼ぶ
    pub fn changes_dir(&self) -> bool {
        self.name == "cd"
            && self
                .wrappers
                .iter()
                .enumerate()
                .all(|(i, w)| w == "builtin" || w == "command" || (i == 0 && w == "time"))
    }

    /// 実行するプログラムの、書いたままのパス。ラッパー（env、`bash [opts] <path>` など）はほどいてある
    pub fn program(&self) -> &str {
        &self.name
    }

    /// `git [global opts] <sub> args…` の sub と args
    pub fn git_subcommand(&self) -> Option<(&str, &[Arg])> {
        let i = self.git.as_ref()?.sub?;
        Some((self.args[i].text.as_str(), &self.args[i + 1..]))
    }

    /// `git -c <設定>` / `--config-env <設定>` の設定（サブコマンドより前）
    pub fn git_config_overrides(&self) -> &[String] {
        self.git.as_ref().map_or(&[], |g| g.config.as_slice())
    }

    /// `gh <words…> args…` の args（例: `gh pr create`）
    pub fn gh_subcommand(&self, words: &[&str]) -> Option<&[Arg]> {
        if basename(&self.name) != "gh" || self.args.len() < words.len() {
            return None;
        }
        if self.args.iter().zip(words).all(|(a, w)| a.text == *w) {
            Some(&self.args[words.len()..])
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 引数の読み取りヘルパー（旧 bash hook の has_flag / opt_value 相当）
// ---------------------------------------------------------------------------

/// いずれかのフラグが `name` または `name=…` の形で現れるか
pub fn has_flag(args: &[Arg], names: &[&str]) -> bool {
    args.iter().any(|a| {
        names
            .iter()
            .any(|n| a.text == *n || a.text.starts_with(&format!("{n}=")))
    })
}

/// 引数が `--help` か `-h` の 1 語だけか（gh はヘルプを表示して終わり、サブコマンドの動作をしない）。
/// ほかの引数と並ぶ `--help` は数えない。前の語が値を取るフラグ（`--body --help`、まとめた短いフラグの `-sdb --help`、
/// 変数から展開されるフラグ）か `--` なら、gh は `--help` を値か位置引数として読んで実行に進む。それを見分けるには
/// gh のフラグの表をコピーすることになり、表が古くなると検査を飛ばす側に倒れる
/// 表を持つ形を試して捨てた経緯と反例は issue #309
pub fn asks_help(args: &[Arg]) -> bool {
    matches!(args, [a] if a.text == "--help" || a.text == "-h")
}

/// ほかの引数と並ぶ `--help` / `-h` を拒否するときに、拒否の理由に添える 1 行（無ければ None）。
/// 理由が挙げる不足のフラグを足すと実行の試みになるので、ヘルプを見る形を示す
pub fn help_hint(args: &[Arg], subcommand: &str) -> Option<String> {
    args.iter()
        .any(|a| a.text == "--help" || a.text == "-h")
        .then(|| {
            format!(
                "ヘルプを見るなら、ほかの引数を付けずに `{subcommand} --help` と書いてください（ほかの引数と並ぶ --help は、gh がフラグの値として読んで実行に進むことがあるので検査します）"
            )
        })
}

/// フラグの値（`--x value` / `--x=value`）。最初に現れたもの
pub fn opt_value<'a>(args: &'a [Arg], names: &[&str]) -> Option<&'a Arg> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        for n in names {
            if a.text == *n {
                return it.next();
            }
        }
    }
    args.iter()
        .find(|a| names.iter().any(|n| a.text.starts_with(&format!("{n}="))))
}

/// 示すコマンドに埋める値を、シェルが 1 語として読む形にする。展開も区切りもしない文字だけならそのまま、ほかは
/// 単一引用符で囲む
pub fn sh_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-+@%:=,".contains(&b));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msys_drive_paths_become_windows_drive_paths() {
        assert_eq!(
            msys_drive("/c/Users/u/repo").as_deref(),
            Some("C:/Users/u/repo")
        );
        assert_eq!(msys_drive("/d").as_deref(), Some("D:/"));
        assert_eq!(msys_drive("/c/").as_deref(), Some("C:/"));
        // ドライブの 1 文字でないもの、Git Bash の mount の下（/tmp、/usr）、すでに Windows の形のものは変えない
        for p in ["/cc/x", "/tmp/x", "/usr", "/", "C:/x", "c/x", "~/x"] {
            assert_eq!(msys_drive(p), None, "{p}");
        }
    }

    #[test]
    fn home_falls_back_to_the_os_home_when_home_is_unset() {
        let os = Some(PathBuf::from("/os/home"));
        assert_eq!(
            home_from(Some("/hh".into()), || os.clone()),
            PathBuf::from("/hh")
        );
        assert_eq!(home_from(None, || os.clone()), PathBuf::from("/os/home"));
        // 空の HOME は無いのと同じ
        assert_eq!(home_from(Some("".into()), || os), PathBuf::from("/os/home"));
        assert_eq!(home_from(None, || None), PathBuf::new());
    }

    #[cfg(unix)]
    #[test]
    fn home_keeps_a_home_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"/home/\xe9t\xe9");
        assert_eq!(home_from(Some(raw.to_owned()), || None), PathBuf::from(raw));
    }

    #[cfg(windows)]
    #[test]
    fn msys_drive_paths_resolve_on_windows() {
        let base = Path::new(r"C:\base");
        assert_eq!(
            resolve(Path::new(r"C:\h"), base, "/c/Users/u"),
            PathBuf::from("C:/Users/u")
        );
        let sh = Shell::parse("cd /d/work && git commit");
        let git = sh.commands().iter().find(|c| c.name == "git").unwrap();
        assert_eq!(sh.target_dir(git, base), PathBuf::from("D:/work"));
    }

    fn cmds(src: &str) -> Vec<Cmd> {
        Shell::parse(src).commands().to_vec()
    }

    #[test]
    fn heredoc_inside_substitution_is_not_a_command() {
        let src = "gh pr create --title \"feat: x\" --body \"$(cat <<'EOF'\n## Summary\ngit push origin main\nEOF\n)\"";
        let cs = cmds(src);
        let names: Vec<&str> = cs.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["gh", "cat"]);
        let body = opt_value(
            cs[0].gh_subcommand(&["pr", "create"]).unwrap(),
            &["--body", "-b"],
        )
        .unwrap();
        assert!(body.raw.contains("## Summary"));
        assert!(!cs[0].has_error);
    }

    fn heredoc(body: &str, quoted: bool) -> Option<Heredoc> {
        Some(Heredoc {
            body: body.to_string(),
            quoted,
            delim: "EOF".to_string(),
        })
    }

    #[test]
    fn stdin_heredoc_belongs_to_its_command() {
        let cs = cmds("git commit -F - <<'EOF'\nfeat: a\n\nbody $X\nEOF\n");
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["commit", "-F", "-"]);
        assert_eq!(cs[0].stdin_heredoc, heredoc("feat: a\n\nbody $X\n", true));
    }

    #[test]
    fn stdin_heredoc_after_a_list_belongs_to_the_last_command() {
        let cs = cmds("cd /x && git add a && git commit -q -F - <<EOF\nfeat: a\nEOF\ngit log -1");
        let names: Vec<&str> = cs.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["cd", "git", "git", "git"]);
        assert_eq!(cs[0].stdin_heredoc, None);
        assert_eq!(cs[1].stdin_heredoc, None);
        assert_eq!(cs[2].args.last().unwrap().text, "-");
        assert_eq!(cs[2].stdin_heredoc, heredoc("feat: a\n", false));
        assert_eq!(cs[3].stdin_heredoc, None);
    }

    #[test]
    fn stdin_heredoc_with_a_command_after_its_operator() {
        let cs = cmds("git commit -F - <<'EOF' && git log -1\nfeat: a\nEOF\n");
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].stdin_heredoc, heredoc("feat: a\n", true));
        assert_eq!(cs[1].git_subcommand().unwrap().0, "log");
        assert_eq!(cs[1].stdin_heredoc, None);
    }

    #[test]
    fn stdin_heredoc_dash_strips_leading_tabs() {
        let cs = cmds("git commit -F - <<-EOF\n\tfeat: a\n\t\tb\n\tEOF\n");
        assert_eq!(cs[0].stdin_heredoc, heredoc("feat: a\nb\n", false));
    }

    #[test]
    fn stdin_heredoc_is_unknown_without_its_delimiter_or_after_another_on_the_line() {
        assert_eq!(
            cmds("git commit -F - <<EOF\nfeat: a\n")[0].stdin_heredoc,
            None
        );
        let cs = cmds("cat <<A && git commit -F - <<B\na\nA\nfeat: b\nB\n");
        let commit = cs.iter().find(|c| c.git_subcommand().is_some()).unwrap();
        assert_eq!(commit.stdin_heredoc, None);
    }

    #[test]
    fn dash_before_a_heredoc_is_an_argument() {
        let cs = cmds("cat - <<EOF\nx\nEOF");
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["-"]);
        let cs = cmds("git commit -F - 2>&1 <<'EOF'\nfeat: a\nEOF\n");
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["commit", "-F", "-"]);
        assert_eq!(cs[0].stdin_heredoc, heredoc("feat: a\n", true));
    }

    fn texts(args: &[Arg]) -> Vec<&str> {
        args.iter().map(|a| a.text.as_str()).collect()
    }

    #[test]
    fn writes_lists_output_redirect_targets() {
        let cs = cmds("cat > m.txt <<'EOF'\nx\nEOF\ngit commit -F m.txt");
        assert_eq!(texts(&cs[0].writes), ["m.txt"]);
        assert_eq!(cs[0].stdin_heredoc, heredoc("x\n", true));
        assert!(cs[1].writes.is_empty());
        // ヒアドキュメントの演算子の後ろに書いたリダイレクトを、tree-sitter-bash はヒアドキュメントの中に置く
        let cs = cmds("cat <<'EOF' > msg.txt\nfeat: a\nEOF\ngit commit -F msg.txt");
        assert_eq!(texts(&cs[0].writes), ["msg.txt"]);
        let cs = cmds("echo x >> 'a b' 2>&1 && sort < in &> out");
        assert_eq!(texts(&cs[0].writes), ["a b"]);
        assert_eq!(texts(&cs[1].writes), ["out"]);
    }

    #[test]
    fn reads_lists_input_redirect_targets() {
        let cs = cmds("wc -l < in.txt && cat 0< 'a b' > out");
        assert_eq!(texts(&cs[0].reads), ["in.txt"]);
        assert_eq!(texts(&cs[1].reads), ["a b"]);
        assert_eq!(texts(&cs[1].writes), ["out"]);
        // here string、ヒアドキュメント、記述子の複製はファイルを読まない
        let cs = cmds("cat <<< x; cat <<'EOF'\nx\nEOF\ncat <&3");
        assert!(cs.iter().all(|c| c.reads.is_empty()));
    }

    /// 複合文に掛かる入力のリダイレクト（`while read …; done < f`）は、書き込み先と同じく複合文の分を持つ
    #[test]
    fn input_redirect_on_a_compound_statement_is_a_read_of_its_own() {
        let sh = Shell::parse("while read -r l; do echo \"$l\"; done < in");
        let reads: Vec<(&str, Vec<&str>)> = sh
            .writers()
            .into_iter()
            .map(|c| (c.name.as_str(), texts(&c.reads)))
            .collect();
        assert_eq!(
            reads,
            [
                ("while … done", vec!["in"]),
                ("read", vec![]),
                ("echo", vec![])
            ]
        );
    }

    /// コマンドの名前と書き込み先（文書順）
    fn writes_by_name(sh: &Shell) -> Vec<(&str, Vec<&str>)> {
        sh.commands()
            .iter()
            .map(|c| (c.name.as_str(), texts(&c.writes)))
            .collect()
    }

    /// 複合文のリダイレクトの名前と書き込み先（文書順）
    fn compound_writes(sh: &Shell) -> Vec<(&str, Vec<&str>)> {
        sh.compound_writes
            .iter()
            .map(|c| (c.name.as_str(), texts(&c.writes)))
            .collect()
    }

    #[test]
    fn redirect_after_a_pipeline_writes_from_its_last_stage() {
        let sh = Shell::parse("sort -u a | uniq > f");
        assert_eq!(writes_by_name(&sh), [("sort", vec![]), ("uniq", vec!["f"])]);
        assert!(sh.compound_writes.is_empty());
        let sh = Shell::parse("echo x | cat >> a.md 2>&1 < in");
        assert_eq!(
            writes_by_name(&sh),
            [("echo", vec![]), ("cat", vec!["a.md"])]
        );
        let sh = Shell::parse("! a | b > f");
        assert_eq!(writes_by_name(&sh), [("a", vec![]), ("b", vec!["f"])]);
    }

    #[test]
    fn redirect_on_a_compound_statement_is_a_write_of_its_own() {
        for (src, name) in [
            ("{ a; b && c | d; } >> f", "{ … }"),
            ("( a; b && c | d ) > f", "( … )"),
            ("if a; then b && c | d; fi > f", "if … fi"),
            ("if a; then b; elif c; then d; else e; fi > f", "if … fi"),
            ("while a; do b && c | d; done < in > f", "while … done"),
            ("until a; do b; c | d; done > f", "until … done"),
            ("for i in 1 2; do a; b && c | d; done > f", "for … done"),
            ("for ((i=0; i<2; i++)); do a; done > f", "for … done"),
            ("case x in y) a; b;; *) c | d;; esac > f", "case … esac"),
            // 単純コマンドの無い文も、ファイルを開く
            ("{ x=1; } > f", "{ … }"),
            ("[[ -f a ]] > f", "[[ … ]]"),
            // パイプラインと並びの最後のステージの複合文
            ("a | { b; c; } > f", "{ … }"),
            ("a && { b; } > f", "{ … }"),
            ("{ a; } > f | b", "{ … }"),
        ] {
            let sh = Shell::parse(src);
            assert_eq!(compound_writes(&sh), [(name, vec!["f"])], "{src}");
            // 中のコマンドの書き込み先には入れない
            assert!(sh.commands().iter().all(|c| c.writes.is_empty()), "{src}");
        }
        // 中のコマンドのリダイレクトは、そのコマンドのもの
        let sh = Shell::parse("{ a > g; b; } > f");
        assert_eq!(writes_by_name(&sh), [("a", vec!["g"]), ("b", vec![])]);
        assert_eq!(compound_writes(&sh), [("{ … }", vec!["f"])]);
        // 文字列の中の複合文も、その位置に読む
        let sh = Shell::parse("bash -c '{ a; } > f; b'; c");
        assert_eq!(names(sh.commands()), ["bash", "a", "b", "c"]);
        assert_eq!(compound_writes(&sh), [("{ … }", vec!["f"])]);
        let w = &sh.compound_writes[0];
        assert!(w.runs_before(&sh.commands()[1]));
        assert!(w.runs_before(&sh.commands()[2]));
        assert!(!w.runs_before(&sh.commands()[3]));
    }

    #[test]
    fn compound_redirect_opens_in_the_shell_outside_it() {
        // 中の `cd`、ラッパーの行き先は当たらず、前の `cd` は当たる
        for src in [
            "( cd /mm; cat a ) > f",
            "{ cd /mm && cat a; } > f",
            "{ env -C /mm ls; } > f",
            "{ git -C /mm log; } > f",
        ] {
            let sh = Shell::parse(src);
            let w = &sh.compound_writes[0];
            assert_eq!(
                sh.target_dir(w, Path::new("/ww")),
                PathBuf::from("/ww"),
                "{src}"
            );
        }
        for src in ["cd /dd; ( cd /mm; cat a ) > f", "cd /dd && { cat a; } > f"] {
            let sh = Shell::parse(src);
            let w = &sh.compound_writes[0];
            assert_eq!(
                sh.target_dir(w, Path::new("/ww")),
                PathBuf::from("/dd"),
                "{src}"
            );
        }
        // ssh の中のコマンドの外で開く
        let sh = Shell::parse("{ ssh h cat x; } > f");
        assert!(!sh.runs_under_ssh_or_login(&sh.compound_writes[0]));
        // 後ろの `( … )` の外のコマンドより前に開く
        for (src, writer) in [
            ("( echo a ) > m.txt && git commit -F m.txt", "( … )"),
            ("{ echo a; } > m.txt; git commit -F m.txt", "{ … }"),
            (
                "if true; then echo a; fi > m.txt; git commit -F m.txt",
                "if … fi",
            ),
        ] {
            assert_eq!(
                writer_of(src, "/ww/m.txt").as_deref(),
                Some(writer),
                "{src}"
            );
        }
        // 中のコマンドより前に開く（`>` は空にする）
        assert_eq!(
            writer_of("{ git commit -F m.txt; } > m.txt", "/ww/m.txt").as_deref(),
            Some("{ … }")
        );
    }

    #[test]
    fn redirects_without_a_command_after_them_are_writes_of_their_own() {
        for (src, name) in [
            ("> f", ">"),
            ("cd /dd && > f", ">"),
            ("export X=1 > f", "export"),
        ] {
            let sh = Shell::parse(src);
            assert_eq!(compound_writes(&sh), [(name, vec!["f"])], "{src}");
            assert!(sh.commands().iter().all(|c| c.writes.is_empty()), "{src}");
        }
        // 並びの前の cd は当たる
        let sh = Shell::parse("cd /dd && > f");
        let w = &sh.compound_writes[0];
        assert_eq!(sh.target_dir(w, Path::new("/ww")), PathBuf::from("/dd"));
    }

    #[test]
    fn prefix_redirects_belong_to_their_command() {
        let sh = Shell::parse(">> f echo x");
        assert_eq!(writes_by_name(&sh), [("echo", vec!["f"])]);
        let sh = Shell::parse("> f cat a > g");
        assert_eq!(writes_by_name(&sh), [("cat", vec!["f", "g"])]);
        // 名前の無いコマンド（代入とリダイレクトだけ）も書く
        let sh = Shell::parse("x=1 > f");
        assert_eq!(texts(&sh.commands()[0].writes), ["f"]);
        assert_eq!(
            writer_of("> m.txt printf x; git commit -F m.txt", "/ww/m.txt").as_deref(),
            Some("printf")
        );
    }

    #[test]
    fn writers_are_in_document_order() {
        let sh = Shell::parse("bash -c '{ a; } > g' | { b; } > f");
        let writers: Vec<(&str, Vec<&str>)> = sh
            .writers()
            .iter()
            .map(|c| (c.name.as_str(), texts(&c.writes)))
            .collect();
        assert_eq!(
            writers,
            [
                ("bash", vec![]),
                ("{ … }", vec!["g"]),
                ("a", vec![]),
                ("{ … }", vec!["f"]),
                ("b", vec![]),
            ]
        );
        // 前に開いた複合文を、後の単純コマンドより先に示す
        assert_eq!(
            writer_of(
                "{ echo a; } > m.txt; cat m.txt; git commit -F m.txt",
                "/ww/m.txt"
            )
            .as_deref(),
            Some("{ … }")
        );
    }

    #[test]
    fn compound_writes_skip_inputs_fd_copies_and_function_definitions() {
        for src in [
            "{ a; b; } < in 2>&1 | c",
            "while read l; do a; done < in",
            "a | b < in",
            // 関数の定義に付けたリダイレクトは、呼んだときに開く
            "g() { a; } > f",
        ] {
            let sh = Shell::parse(src);
            // 入力のリダイレクトは読み元だけを持つ（書き込み先は無い）
            assert!(
                sh.compound_writes.iter().all(|c| c.writes.is_empty()),
                "{src}"
            );
            assert!(sh.commands().iter().all(|c| c.writes.is_empty()), "{src}");
        }
    }

    /// 最初の `git commit` より前に `path` を引数に取るか書くコマンドの名前。行き先は `/w`
    fn writer_of(src: &str, path: &str) -> Option<String> {
        let sh = Shell::parse(src);
        let commit = sh
            .commands()
            .iter()
            .find(|c| c.git_subcommand().is_some_and(|(sub, _)| sub == "commit"))
            .unwrap();
        sh.writer_before(commit, Path::new("/ww"), Path::new(path))
            .map(|c| c.name.clone())
    }

    #[test]
    fn writer_before_expands_variables_assigned_literally() {
        for (src, path, writer) in [
            (
                "S=/ss; cat > $S/m.txt <<'EOF2'\nx\nEOF2\ngit commit -F /ss/m.txt",
                "/ss/m.txt",
                "cat",
            ),
            (
                "S=/ss; sed -i '1s/.*/yy/' $S/m.txt; git commit -F /ss/m.txt",
                "/ss/m.txt",
                "sed",
            ),
            (
                "S=\"/ss\"; cat > \"${S}/m.txt\" && git commit -F /ss/m.txt",
                "/ss/m.txt",
                "cat",
            ),
            // 相対の値は、書くコマンドの行き先からの相対
            (
                "S=sub; printf x >> $S/m.txt; git commit -F sub/m.txt",
                "/ww/sub/m.txt",
                "printf",
            ),
        ] {
            assert_eq!(writer_of(src, path).as_deref(), Some(writer), "{src}");
        }
        // 値が決まり、別のパスを指す
        assert_eq!(
            writer_of(
                "S=/aa; cat > $S/m.txt; git commit -F /ss/m.txt",
                "/ss/m.txt"
            ),
            None
        );
        // 単引用符の中の `$S` は字面
        assert_eq!(
            writer_of(
                "S=/ss; cat > '$S/m.txt'; git commit -F /ss/m.txt",
                "/ss/m.txt"
            ),
            None
        );
        assert_eq!(
            writer_of("cat > '$S/m.txt'; git commit -F x", "/ww/$S/m.txt").as_deref(),
            Some("cat")
        );
    }

    #[test]
    fn writer_before_counts_undecided_expansions_whose_literal_tail_matches() {
        // 値が決まらない（代入が無い、値が展開を含む、値が 2 つある、ほかの展開）とき、最後の展開の後ろの字面が
        // パスの末尾に合えば、書きうるものとして数える
        for src in [
            "cat > $T/m.txt; git commit -F /s/m.txt",
            "T=$(mktemp -d); cat > $T/m.txt; git commit -F /s/m.txt",
            "T=/a; T=/s; cat > $T/m.txt; git commit -F /s/m.txt",
            "cat > \"$(pwd)/m.txt\"; git commit -F /s/m.txt",
            "sed -i x ${T:-/s}/m.txt; git commit -F /s/m.txt",
        ] {
            assert!(writer_of(src, "/s/m.txt").is_some(), "{src}");
        }
        // 字面の末尾が合わないか、展開の後ろに字面が無いか、字面がパスの要素の途中から始まる
        for src in [
            "cat > $T/other.txt; git commit -F /s/m.txt",
            "cp notes $VERSION.txt; git commit -F /s/m.txt",
            "cat > ${T}m.txt; git commit -F /s/m.txt",
            "git add $FILES; git commit -F /s/m.txt",
            "echo \"$T\"; git commit -F /s/m.txt",
        ] {
            assert_eq!(writer_of(src, "/s/m.txt"), None, "{src}");
        }
    }

    #[test]
    fn quoted_heredoc_operator_is_a_string() {
        let cs = cmds("echo \"a << b\"; git push origin main");
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[1].git_subcommand().unwrap().0, "push");
    }

    #[test]
    fn unquote_variants() {
        let cs = cmds("x 'a b' \"c d\" e --title=\"f g\" -f query='h' $'i'");
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["a b", "c d", "e", "--title=f g", "-f", "query=h", "i"]);
        assert!(!cs[0].has_error);
    }

    #[test]
    fn double_quoted_string_keeps_newlines_and_spaces_between_parts() {
        // 改行と、改行に続く空白（閉じる引用符の前のものも）は字面のまま残る。展開は字面のまま、行の継続
        // （`\` と改行）は除く
        let cs = cmds("x \"\na b\n\nc $X d \n\n e\\\n f\n\"");
        assert_eq!(cs[0].args[0].text, "\na b\n\nc $X d \n\n e f\n");
        let cs = cmds("x \"$Y\n\n${Z}\"");
        assert_eq!(cs[0].args[0].text, "$Y\n\n${Z}");
        for (src, text) in [
            ("x \"a\n  \"", "a\n  "),
            ("x \"a\n\t\"", "a\n\t"),
            ("x \"$X\n  \"", "$X\n  "),
            ("x \"  \n  \"", "  \n  "),
        ] {
            assert_eq!(cmds(src)[0].args[0].text, text, "{src:?}");
        }
    }

    #[test]
    fn expansions_stay_literal() {
        let cs = cmds("git add \"$FILE\" ${DIR}/x $(basename y)");
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["add", "$FILE", "${DIR}/x", "$(basename y)"]);
    }

    #[test]
    fn git_subcommand_skips_global_options() {
        let cs = cmds("git -C /repo -c core.autocrlf=false --no-pager commit -am x");
        let (sub, args) = cs[0].git_subcommand().unwrap();
        assert_eq!(sub, "commit");
        assert_eq!(args[0].text, "-am");
        assert!(cmds("git log --grep commit")[0].git_subcommand().unwrap().0 == "log");
    }

    #[test]
    fn escape_assignment_anywhere() {
        let esc = |src: &str| Shell::parse(src).escape("ALLOW_PROTECTED_PUSH");
        assert_eq!(
            esc("ALLOW_PROTECTED_PUSH=テスト用 git push --force"),
            Escape::Given
        );
        assert_eq!(
            esc("ALLOW_PROTECTED_PUSH=テスト用; git push"),
            Escape::Given
        );
        assert_eq!(esc("ALLOW_PROTECTED_PUSH=0 git push"), Escape::Absent);
        assert_eq!(esc("echo ALLOW_PROTECTED_PUSH=テスト用"), Escape::Absent);
    }

    // 値は理由の文字列で、空白を除いた幅（ASCII は 1、それ以外は 2）が 6 以上（ADR-0023）
    #[test]
    fn escape_needs_a_reason_of_width_six() {
        let esc = |v: &str| {
            Shell::parse(&format!("ALLOW_PROTECTED_PUSH={v} git push"))
                .escape("ALLOW_PROTECTED_PUSH")
        };
        assert!(matches!(esc("1"), Escape::Short));
        assert!(matches!(esc("force"), Escape::Short));
        assert!(matches!(esc("確認"), Escape::Short));
        assert!(matches!(esc("aaaaaa"), Escape::Given));
        assert!(matches!(esc("差分同一"), Escape::Given));
        assert!(matches!(esc("'  abcdef  '"), Escape::Given));
        assert!(matches!(
            Shell::parse("git push").escape("ALLOW_PROTECTED_PUSH"),
            Escape::Absent
        ));
        // 内側の空白（全角空白、NBSP を含む）で幅を水増しできない
        assert!(matches!(esc("'a    b'"), Escape::Short));
        assert!(matches!(esc("'a　　　b'"), Escape::Short));
        assert!(matches!(esc("'a\u{a0}\u{a0}\u{a0}\u{a0}b'"), Escape::Short));
        assert!(matches!(esc("'　　　'"), Escape::Absent));
        // EM SPACE（U+2003）のような Unicode の空白も除く
        assert!(matches!(
            esc("'a\u{2003}\u{2003}\u{2003}\u{2003}b'"),
            Escape::Short
        ));
        // ANSI-C 文字列とバックスラッシュは、字面の長さと渡る値が違うので数えない
        assert!(matches!(esc("$'\\t\\t\\t'"), Escape::Expanded));
        assert!(matches!(esc("$'abc'"), Escape::Expanded));
        assert!(matches!(esc("a\\ \\ \\ \\ b"), Escape::Short));
        // 展開は記録に残らないので幅に数えない。字面だけで足りなければ Expanded（展開後しか見えない層のために
        // Short と区別する）、足りれば Given
        assert!(matches!(esc("$REASON"), Escape::Expanded));
        assert!(matches!(esc("\"$(cat r.txt)\""), Escape::Expanded));
        assert!(matches!(esc("\"ab $X\""), Escape::Expanded));
        assert!(matches!(esc("ab$X"), Escape::Expanded));
        assert!(matches!(esc("<(true)"), Escape::Expanded));
        assert!(matches!(esc("$((1+1))"), Escape::Expanded));
        assert!(matches!(esc("\"rebase のみ $X\""), Escape::Given));
        assert!(matches!(
            esc("\"rebase のみ、PR #$(gh pr view)\""),
            Escape::Given
        ));
        assert!(matches!(esc("abcdef$X"), Escape::Given));
        assert!(matches!(
            Shell::parse("ALLOW_PROTECTED_PUSH=$R git push; ALLOW_PROTECTED_PUSH=1 true")
                .escape("ALLOW_PROTECTED_PUSH"),
            Escape::Expanded
        ));
        // 0 と空（空白だけを含む）は、付けていないものとして扱う
        assert!(matches!(esc("0"), Escape::Absent));
        assert!(matches!(esc("''"), Escape::Absent));
        assert!(matches!(esc("'     '"), Escape::Absent));
        // 同じ名前の代入が複数あれば、短い値が 1 つでもあれば短い扱い（後ろの代入で上書きできない）
        assert!(matches!(
            Shell::parse(
                "ALLOW_PROTECTED_PUSH=1 git push --force; ALLOW_PROTECTED_PUSH=placeholder true"
            )
            .escape("ALLOW_PROTECTED_PUSH"),
            Escape::Short
        ));
    }

    #[test]
    fn target_dir_prefers_git_c_then_preceding_cd() {
        let base = Path::new("/base");
        let sh = Shell::parse("cd /aa && git -C /bb commit");
        let cs = sh.commands();
        assert_eq!(sh.target_dir(&cs[1], base), PathBuf::from("/bb"));

        let sh = Shell::parse("cd /aa; cd sub && git commit && cd /zz");
        let cs = sh.commands();
        let git = cs.iter().find(|c| c.name == "git").unwrap();
        assert_eq!(sh.target_dir(git, base), PathBuf::from("/aa/sub"));

        let sh = Shell::parse("git commit && cd /zz");
        let cs = sh.commands();
        assert_eq!(sh.target_dir(&cs[0], base), PathBuf::from("/base"));
    }

    #[test]
    fn cd_inside_substitution_or_subshell_does_not_change_parent_dir() {
        let base = Path::new("/base");
        let sh = Shell::parse("echo $(cd /aa && pwd) && git commit");
        let cs = sh.commands();
        let git = cs.iter().find(|c| c.name == "git").unwrap();
        assert_eq!(sh.target_dir(git, base), PathBuf::from("/base"));

        let sh = Shell::parse("(cd /aa) ; git commit");
        let cs = sh.commands();
        let git = cs.iter().find(|c| c.name == "git").unwrap();
        assert_eq!(sh.target_dir(git, base), PathBuf::from("/base"));

        // 同じサブシェルの中なら効く
        let sh = Shell::parse("(cd /aa && git commit)");
        let cs = sh.commands();
        let git = cs.iter().find(|c| c.name == "git").unwrap();
        assert_eq!(sh.target_dir(git, base), PathBuf::from("/aa"));
    }

    #[test]
    fn commands_under_sudo_login_or_ssh_do_not_run_in_a_local_directory() {
        // sudo -i は対象の利用者のホームで、ssh は接続先で走る。どちらも手元に実在しない場所から始まる。ssh の
        // 中の cd と git -C は手元のパスに解決しない。sudo -i の中の ~ は対象の利用者のホーム
        let base = Path::new("/base");
        let dir_of_git = |src: &str| {
            let sh = Shell::parse(src);
            let git = sh.commands().iter().find(|c| c.name == "git").unwrap();
            sh.target_dir(git, base)
        };
        for src in [
            "sudo -i git commit",
            "sudo --login git commit",
            "sudo -i bash -c 'git commit'",
            "sudo -i bash -c 'cd ~/repo && git commit'",
            "sudo -i -u slurm bash -c 'cd repo && git commit'",
            "cd /aa && sudo -i git commit",
            "ssh host git commit",
            "ssh host 'cd /aa && git commit'",
            "ssh host 'cd ~/repo && git commit'",
            "cd /aa && ssh host git -C /bb commit",
            "ssh host bash -c 'cd /aa && git commit'",
        ] {
            let dir = dir_of_git(src);
            assert!(
                !dir.starts_with("/aa") && !dir.starts_with("/bb"),
                "{src}: {}",
                dir.display()
            );
            assert_ne!(dir, PathBuf::from("/base"), "{src}");
            assert_ne!(dir, home().join("repo"), "{src}");
        }
        // sudo -i / ssh の外のコマンドは手元のディレクトリのまま。-i の無い sudo は手元の cwd で走る
        assert_eq!(
            dir_of_git("ssh host true; git commit"),
            PathBuf::from("/base")
        );
        assert_eq!(dir_of_git("sudo -E git commit"), PathBuf::from("/base"));
        // sudo -i の前の env -C は、sudo -i が移る前に効く
        let dir = dir_of_git("env -C /aa sudo -i git commit");
        assert!(!dir.starts_with("/aa") && dir != Path::new("/base"));
        // 包んだコマンドの引数の ~ は外側のシェルが展開するので、手元の利用者のホーム
        assert_eq!(
            dir_of_git("sudo -i git -C ~/repo commit"),
            home().join("repo")
        );
        assert_eq!(
            dir_of_git("sudo -i env -C ~/repo git commit"),
            home().join("repo")
        );
        // sudo -i は手元で走るので、中の絶対パスは手元のもの
        assert_eq!(
            dir_of_git("sudo -i bash -c 'cd /aa && git commit'"),
            PathBuf::from("/aa")
        );
        assert_eq!(
            dir_of_git("cd /aa && sudo -i git -C /bb commit"),
            PathBuf::from("/bb")
        );
        assert_eq!(
            dir_of_git("sudo -s bash -c 'cd /aa && git commit'"),
            PathBuf::from("/aa")
        );
    }

    #[test]
    fn command_in_message_is_data() {
        let cs = cmds("git commit -m \"docs: run git add -A\"");
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].git_subcommand().unwrap().0, "commit");
    }

    #[test]
    fn unbalanced_quote_marks_error() {
        // 閉じていないクォートは引数にならず、コマンドの直後に ERROR として残る
        assert!(cmds("git add \"unterminated")[0].has_error);
        assert!(cmds("git add 'x")[0].has_error);
        assert!(!cmds("git add 'x y'")[0].has_error);
    }

    fn names(cs: &[Cmd]) -> Vec<&str> {
        cs.iter().map(|c| c.name.as_str()).collect()
    }

    /// bash の二重引用符の文字列として 1 段包む（`"` と `\` をエスケープする）
    fn wrap(src: &str) -> String {
        format!(
            "bash -c \"{}\"",
            src.replace('\\', "\\\\").replace('"', "\\\"")
        )
    }

    #[test]
    fn bash_options_are_skipped_before_the_script() {
        for src in [
            "bash -x s.sh a",
            "bash -e s.sh a",
            "sh -eu s.sh a",
            "bash -o pipefail s.sh a",
            "bash --rcfile r s.sh a",
            "bash -- s.sh a",
            "bash +O extglob s.sh a",
            "bash -xeu -o errexit -- s.sh a",
            "nohup bash -x s.sh a",
        ] {
            let cs = cmds(src);
            assert_eq!(cs[0].program(), "s.sh", "{src}");
            assert_eq!(cs[0].args[0].text, "a", "{src}");
            assert!(!cs[0].opaque, "{src}");
        }
        // -n は構文を調べるだけで実行しない
        assert_eq!(cmds("bash -n s.sh")[0].program(), "bash");
    }

    #[test]
    fn commands_on_separate_lines_of_a_double_quoted_shell_string_stay_apart() {
        let cs = cmds("bash -c \"echo x\ngit push --force origin main\"");
        assert_eq!(names(&cs), ["bash", "echo", "git"]);
        assert_eq!(cs[2].git_subcommand().unwrap().0, "push");
    }

    #[test]
    fn shell_strings_are_parsed_recursively() {
        let cs = cmds("bash -c 'cd /a && git commit --no-verify -m x' arg0");
        assert_eq!(names(&cs), ["bash", "cd", "git"]);
        assert_eq!(cs[2].git_subcommand().unwrap().0, "commit");
        assert!(cs[2].args.iter().any(|a| a.text == "--no-verify"));
        // 文字列の中のコマンドは、外側の bash より後ろ、次の外側のコマンドより前の位置を持つ
        let cs = cmds("bash -ec 'sbatch' && squeue");
        assert_eq!(names(&cs), ["bash", "sbatch", "squeue"]);
        assert!(cs[0].start < cs[1].start && cs[1].start < cs[2].start);
        // 入れ子
        let cs = cmds("sh -c \"bash -c 'sbatch'\"");
        assert_eq!(names(&cs), ["sh", "bash", "sbatch"]);
        // 外側の環境変数の変更は、中のコマンドに効く。ディレクトリは外側のコマンドに残し、target_dir が当てる
        let cs = cmds("env -u CLAUDECODE -C /x FOO=1 bash -c 'git commit'");
        assert_eq!(
            cs[1].env,
            [
                EnvChange::Unset("CLAUDECODE".to_string()),
                EnvChange::Set("FOO".to_string(), "1".to_string())
            ]
        );
        assert_eq!(cs[0].dirs, ["/x"]);
        assert!(cs[0].spawns.is_some() && cs[1].dirs.is_empty());
        // watch、ssh、eval は残りの語を空白でつないだ文字列を sh -c で実行する
        assert_eq!(
            names(&cmds("watch -n 5 'squeue; sbatch'")),
            ["watch", "squeue", "sbatch"]
        );
        assert_eq!(names(&cmds("ssh r995 sbatch --wrap x")), ["ssh", "sbatch"]);
        assert_eq!(names(&cmds("eval git commit -n")), ["eval", "git"]);
        assert_eq!(
            names(&cmds("flock /tmp/l -c 'sbatch'")),
            ["flock", "sbatch"]
        );
    }

    #[test]
    fn backslash_escapes_are_removed_like_bash() {
        let cs = cmds(r#"x a\ b "c\"d" 'e\f' g\\h "i\$j" "k\l""#);
        let t: Vec<&str> = cs[0].args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(t, ["a b", "c\"d", "e\\f", "g\\h", "i$j", "k\\l"]);
        // printf %q の形で入れ子にした文字列も、1 段ずつ読める
        let cs = cmds(r"bash -c bash\ -c\ sbatch\\\ --wrap\\\ true");
        assert_eq!(names(&cs), ["bash", "bash", "sbatch"]);
    }

    #[test]
    fn nesting_beyond_the_depth_limit_is_opaque() {
        let five = (0..5).fold("sbatch".to_string(), |s, _| wrap(&s));
        let sh = Shell::parse(&five);
        assert!(sh.commands().iter().any(|c| c.program() == "sbatch"));
        assert!(sh.commands().iter().all(|c| !c.opaque));
        let six = wrap(&five);
        let sh = Shell::parse(&six);
        assert!(!sh.commands().iter().any(|c| c.program() == "sbatch"));
        assert!(sh.commands().iter().any(|c| c.opaque));
        assert!(sh.runs_program("sbatch", |p| p == "sbatch"));
        assert!(!sh.runs_program("squeue", |p| p == "squeue"));
    }

    #[test]
    fn opaque_forms_run_the_word_when_it_appears_anywhere() {
        let runs =
            |src: &str| Shell::parse(src).runs_program("sbatch", |p| basename(p) == "sbatch");
        for src in [
            "CMD=sbatch; $CMD --wrap x",
            "source run-sbatch.sh",
            ". ./run-sbatch.sh",
            "bash -s < run-sbatch.sh",
            "bash < run-sbatch.sh",
            "echo 'sbatch --wrap x' | sh",
            "$(which sbatch) --wrap x",
            "CMD='sbatch --wrap x'; eval \"$CMD\"",
            "bash \"$SCRIPT\" sbatch",
            "ssh r995 < run-sbatch.sh",
            "sudo -s < run-sbatch.sh",
            "script log.txt < run-sbatch.sh",
            "sbatch --wrap x",
        ] {
            assert!(runs(src), "{src}");
        }
        for src in [
            "$CMD --wrap x",
            "eval \"$CMD\"",
            "source venv/bin/activate",
            "bash -s < run.sh",
            "ssh r995",
            "echo sbatch",
            "grep sbatch f",
            "bash -c 'echo sbatch'",
        ] {
            assert!(!runs(src), "{src}");
        }
        // 名前に展開があっても、basename が字面ならプログラムは決まる
        let cs = cmds("$HOME/.claude/scripts/slurm-run.sh -t 5");
        assert_eq!(cs[0].program(), "$HOME/.claude/scripts/slurm-run.sh");
        assert!(!cs[0].opaque);
        assert!(cmds("~/x/$SCRIPT")[0].opaque);
        assert!(cmds("`which sbatch` x")[0].opaque);
        // 展開の中の `/` は字面の区切りではない。字面の `/` の後ろに展開が無ければ決まる
        assert!(cmds("${SB:-/usr/bin/sbatch} --wrap x")[0].opaque);
        assert!(cmds("$(command -v /usr/bin/sbatch) --wrap x")[0].opaque);
        assert!(cmds("$(find /usr/bin -name sbatch) x")[0].opaque);
        assert!(cmds("$X.sh")[0].opaque);
        assert!(!cmds("\"$HOME\"/x/slurm-run.sh")[0].opaque);
        assert!(!cmds("${DIR}/slurm-run.sh")[0].opaque);
        assert!(!cmds("\"$DIR/slurm-run.sh\"")[0].opaque);
    }

    #[test]
    fn assignments_and_escapes_inside_shell_strings_are_read() {
        let sh = Shell::parse("bash -c 'CLAUDECODE=0; git commit'");
        assert!(
            sh.assignments()
                .contains(&("CLAUDECODE".to_string(), "0".to_string()))
        );
        assert!(Shell::parse("bash -c 'unset CLAUDECODE; git commit'").unsets("CLAUDECODE"));
        assert_eq!(
            Shell::parse("bash -c 'ALLOW_PROTECTED_PUSH=テスト用 git push'")
                .escape("ALLOW_PROTECTED_PUSH"),
            Escape::Given
        );
        assert_eq!(
            Shell::parse("ALLOW_PROTECTED_PUSH=テスト用 bash -c 'ALLOW_PROTECTED_PUSH=1 git push'")
                .escape("ALLOW_PROTECTED_PUSH"),
            Escape::Short
        );
    }

    #[test]
    fn preceding_cd_applies_inside_subshells_and_shell_strings() {
        let base = Path::new("/base");
        let dir_of_git = |src: &str| {
            let sh = Shell::parse(src);
            let git = sh.commands().iter().find(|c| c.name == "git").unwrap();
            sh.target_dir(git, base)
        };
        assert_eq!(dir_of_git("cd /aa; (git commit)"), PathBuf::from("/aa"));
        assert_eq!(
            dir_of_git("cd /aa && echo $(git commit)"),
            PathBuf::from("/aa")
        );
        assert_eq!(
            dir_of_git("cd /aa; bash -c 'cd b && git commit'"),
            PathBuf::from("/aa/b")
        );
        assert_eq!(
            dir_of_git("bash -c 'cd /aa'; git commit"),
            PathBuf::from("/base")
        );
        assert_eq!(
            dir_of_git("env -C /xx bash -c 'git commit'"),
            PathBuf::from("/xx")
        );
        assert_eq!(dir_of_git("(cd /aa); git commit"), PathBuf::from("/base"));
        // 外側の env -C / sudo -D は、文字列の中の cd より前に当たる
        assert_eq!(
            dir_of_git("env -C /xx bash -c 'cd /yy && git commit'"),
            PathBuf::from("/yy")
        );
        assert_eq!(
            dir_of_git("env -C x bash -c 'cd y && git commit'"),
            PathBuf::from("/base/x/y")
        );
        assert_eq!(
            dir_of_git("sudo -E -D /xx bash -c 'cd y && git commit'"),
            PathBuf::from("/xx/y")
        );
        assert_eq!(
            dir_of_git("cd /aa; env -C x bash -c \"env -C y bash -c 'cd z && git commit'\""),
            PathBuf::from("/aa/x/y/z")
        );
        assert_eq!(
            dir_of_git("env -C /xx bash -c 'git commit'; cd /zz"),
            PathBuf::from("/xx")
        );
    }

    #[test]
    fn substitutions_inside_shell_strings_are_collected_once() {
        // 二重引用符の中の置換は外側のシェルが展開するので、外側のスコープで 1 回だけ読む
        let cs = cmds("bash -c \"git commit -m $(date)\"; git push");
        assert_eq!(names(&cs), ["bash", "git", "date", "git"]);
        let date = cs.iter().find(|c| c.name == "date").unwrap();
        assert_eq!(date.scope.len(), 1);
        assert!(!cs[1].scope.starts_with(&date.scope));
        let cs = cmds("ssh host \"cd $(pwd) && git commit\"");
        assert_eq!(names(&cs), ["ssh", "cd", "git", "pwd"]);
        // 代入の中と、文字列以外の引数（$0 以降）の中の置換は、文字列の外なので読む
        let cs = cmds("FOO=$(x) bash -c 'y' \"$(z)\"");
        assert_eq!(cs.iter().filter(|c| c.name == "x").count(), 1);
        assert_eq!(cs.iter().filter(|c| c.name == "y").count(), 1);
        assert_eq!(cs.iter().filter(|c| c.name == "z").count(), 1);
        // 単引用符の中の置換は bash が展開するので、文字列の解析で読む
        let cs = cmds("bash -c 'git commit -m $(date)'");
        assert_eq!(names(&cs), ["bash", "git", "date"]);
    }

    #[test]
    fn runs_program_searches_unescaped_inner_sources() {
        // 外側の字面は sb\atch で、文字列をほどくと sbatch になる。決まらない $X と一緒なら止める側
        let sh = Shell::parse("bash -c \\$X\\ sb\\atch");
        assert!(sh.commands().iter().any(|c| c.opaque));
        assert!(sh.runs_program("sbatch", |p| p == "sbatch"));
    }

    #[test]
    fn helpers() {
        let cs = cmds("gh pr merge 12 --merge -d --subject=\"x\"");
        let args = cs[0].gh_subcommand(&["pr", "merge"]).unwrap();
        assert!(has_flag(args, &["--merge", "-m"]));
        assert!(has_flag(args, &["--delete-branch", "-d"]));
        assert_eq!(
            opt_value(args, &["--subject", "-t"]).unwrap().text,
            "--subject=x"
        );
        let am = cmds("git commit -am x");
        let (sub, args) = am[0].git_subcommand().unwrap();
        assert!(crate::git_args::git_flag(sub, args, Some('a'), &[]));
        let all = cmds("git commit --all");
        let (sub, args) = all[0].git_subcommand().unwrap();
        assert!(!crate::git_args::git_flag(sub, args, Some('a'), &[]));
    }

    #[test]
    fn sh_word_quotes_branch_names_the_shell_would_expand() {
        // 付け替えの手順はそのまま貼って実行されるので、git が許すブランチ名の $ ; ' を語のまま渡す
        assert_eq!(sh_word("main"), "main");
        assert_eq!(sh_word("release/1.2_x-y"), "release/1.2_x-y");
        assert_eq!(sh_word("feat/$USER"), "'feat/$USER'");
        assert_eq!(sh_word("a;b"), "'a;b'");
        assert_eq!(sh_word("it's"), "'it'\\''s'");
    }
}
