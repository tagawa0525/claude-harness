//! ルール = 1 つのツールの呼び出しへの 1 つの検査。Bash のルールの名前は、移す前の bash hook のファイル名から .sh を除いたもの

use crate::input::Input;
use crate::output::Finding;
use crate::shell::{Cmd, Escape, Shell};
use crate::unwrap::basename;

pub trait Rule: Sync {
    fn name(&self) -> &'static str;
    fn check(&self, input: &Input, shell: &Shell) -> Vec<Finding>;
    /// 検査する Claude Code のツールの名前（hook の入力の tool_name）の並び
    fn tools(&self) -> &'static [&'static str] {
        &["Bash"]
    }
    /// ルール全体を解除するエスケープの名前。`check` の結果に `apply_escape` で当てる（ADR-0023）。
    /// 検査ごとに別のエスケープを持つルールは None を返し、`check` の中で当てる
    fn escape(&self) -> Option<&'static str> {
        None
    }
}

/// ルールを評価し、エスケープを当てた結果を返す。理由つきなら評価しない（gitleaks や gh の呼び出しを
/// 伴うルールを、解除する指定があるのに実行しない）。値が短ければ評価し、止めるときだけ理由を求める
pub fn run(rule: &dyn Rule, input: &Input, shell: &Shell) -> Vec<Finding> {
    let Some(name) = rule.escape() else {
        return rule.check(input, shell);
    };
    match shell.escape(name) {
        Escape::Given => Vec::new(),
        Escape::Absent => rule.check(input, shell),
        esc @ (Escape::Short | Escape::Expanded) => {
            apply_escape(esc, name, rule.check(input, shell))
        }
    }
}

/// 止める判定にエスケープを当てる（ADR-0023）。止めないならエスケープは見ない（付けていても咎めない）。
/// 理由つきなら通す。値が理由として短ければ、本来の文言（何を止めたか、正規の修正方法）に理由を求める行を追加する
pub fn apply_escape(esc: Escape, name: &str, mut findings: Vec<Finding>) -> Vec<Finding> {
    if findings.is_empty() {
        return findings;
    }
    match esc {
        Escape::Absent => findings,
        Escape::Short | Escape::Expanded => {
            findings.push(Finding::Deny(reason_required(name)));
            findings
        }
        Escape::Given => Vec::new(),
    }
}

/// 理由の文字列の列（pre-merge-check の reasons）にエスケープを当てる
pub fn apply_escape_to_reasons(esc: Escape, name: &str, mut reasons: Vec<String>) -> Vec<String> {
    if reasons.is_empty() {
        return reasons;
    }
    match esc {
        Escape::Absent => reasons,
        Escape::Short | Escape::Expanded => {
            reasons.push(reason_required(name));
            reasons
        }
        Escape::Given => Vec::new(),
    }
}

/// 値が短いエスケープを止める文言。しきい値は書かない（長さに合わせた無意味な値を誘うため）
pub fn reason_required(name: &str) -> String {
    format!("{name} には理由を記載してください（{name}=<理由> の形で、値はそのまま記録に残ります）")
}

/// 同じコマンドで `cmd` より前に走る前段（[`Shell::commands_before`]。`cd` は数えない）の名前を、重ねずに順に。
/// 拒むとコマンド全体が止まり、これらも走らないことを文言で示すのに使う。git と gh はサブコマンドまで挙げる
/// （`git add` と `git switch`、`gh issue` と `gh pr` を区別する）
pub(super) fn earlier_step_names(shell: &Shell, cmd: &Cmd) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for c in shell.commands_before(cmd) {
        let program = basename(c.program());
        let name = match program {
            "git" => match c.git_subcommand() {
                Some((sub, _)) => format!("git {sub}"),
                None => program.to_string(),
            },
            // gh は `gh pr checks` と `gh pr merge` を分けるために 2 語まで
            "gh" => std::iter::once("gh")
                .chain(c.args.iter().take(2).map(|a| a.text.as_str()))
                .collect::<Vec<_>>()
                .join(" "),
            _ => program.to_string(),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// deny 文言の末尾に置く、エスケープの付け方の案内。「〜なら付けてよい」の条件は列挙しない
pub fn escape_hint(name: &str) -> String {
    format!(
        "どうしても拒否を解除するときは、理由を値にして {name}=<理由> をコマンドに付けてください（理由はそのまま記録に残ります）。その理由が機械で判定できるものなら hook の不足なので、issue に書いてください"
    )
}

mod block_claude_generated_write;
mod block_main_commit;
pub(crate) use block_main_commit::main_commit_blocked;
mod block_nested_heredoc_same_delimiter;
mod block_no_verify;
mod block_secret_commit;
mod block_secret_read;
mod block_windows_double_backslash;
mod check_commit_message;
mod check_merge_body_ja_terms;
pub(crate) use check_merge_body_ja_terms::ja_terms;
mod check_merge_review;
mod count_review_rounds;
pub(crate) use count_review_rounds::{branch_file_name, is_word_stop, round_ran_at, rounds};
mod delegate_report_fields;
mod delegate_request_fields;
mod guard_branch_base;
mod guard_delegate_wait;
mod guard_errexit;
mod guard_exclusive_slurm;
pub(crate) use guard_exclusive_slurm::exclusive_job;
mod guard_gh_api;
mod guard_gh_run_rerun;
mod guard_git_add;
mod guard_git_amend;
mod guard_git_merge;
mod guard_git_push;
mod guard_git_reset_hard;
mod guard_git_stash;
mod guard_memory_bash_write;
mod guard_sbatch;
mod guard_track_remote;
mod pre_git_merge_check;
mod pre_merge_check;
pub use pre_merge_check::local_review_covers_for_pr;
pub(crate) use pre_merge_check::local_review_mark;
mod pre_pr_create_check;
mod require_background_wait;
mod require_pipefail;
mod scratchpad_repo;
#[cfg(test)]
mod test_util;
mod warn_large_commit;

pub fn all() -> &'static [&'static dyn Rule] {
    &[
        &block_claude_generated_write::BlockClaudeGeneratedWrite,
        &guard_memory_bash_write::GuardMemoryBashWrite,
        &require_background_wait::RequireBackgroundWait,
        &require_pipefail::RequirePipefail,
        &guard_errexit::GuardErrexit,
        &guard_sbatch::GuardSbatch,
        &guard_delegate_wait::GuardDelegateWait,
        &block_main_commit::BlockMainCommit,
        &warn_large_commit::WarnLargeCommit,
        &guard_git_add::GuardGitAdd,
        &guard_git_push::GuardGitPush,
        &guard_branch_base::GuardBranchBase,
        &guard_track_remote::GuardTrackRemote,
        &block_secret_commit::BlockSecretCommit,
        &block_secret_read::BlockSecretRead,
        &block_no_verify::BlockNoVerify,
        &guard_gh_run_rerun::GuardGhRunRerun,
        &guard_gh_api::GuardGhApi,
        &pre_pr_create_check::PrePrCreateCheck,
        &pre_merge_check::PreMergeCheck,
        &pre_git_merge_check::PreGitMergeCheck,
        &check_merge_body_ja_terms::CheckMergeBodyJaTerms,
        &check_commit_message::CheckCommitMessage,
        &check_merge_review::CheckMergeReview,
        &guard_git_merge::GuardGitMerge,
        &guard_git_stash::GuardGitStash,
        &guard_git_reset_hard::GuardGitResetHard,
        &guard_git_amend::GuardGitAmend,
        &guard_exclusive_slurm::GuardExclusiveSlurm,
        &block_nested_heredoc_same_delimiter::BlockNestedHeredocSameDelimiter,
        &block_windows_double_backslash::BlockWindowsDoubleBackslash,
        &delegate_request_fields::DelegateRequestFields,
        &delegate_report_fields::DelegateReportFields,
        &count_review_rounds::CountReviewRounds,
    ]
}

pub fn names() -> Vec<&'static str> {
    all().iter().map(|r| r.name()).collect()
}

pub fn by_name(name: &str) -> Option<&'static dyn Rule> {
    all().iter().copied().find(|r| r.name() == name)
}

/// tool_name のツールを検査するルール
pub fn for_tool(tool_name: &str) -> Vec<&'static dyn Rule> {
    all()
        .iter()
        .copied()
        .filter(|r| r.tools().contains(&tool_name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_for(tool_name: &str) -> Vec<&'static str> {
        for_tool(tool_name).iter().map(|r| r.name()).collect()
    }

    #[test]
    fn agent_tool_runs_only_the_delegate_request_check() {
        assert_eq!(names_for("Agent"), ["delegate-request-fields"]);
    }

    #[test]
    fn report_tools_run_only_the_delegate_report_check() {
        assert_eq!(names_for("SendMessage"), ["delegate-report-fields"]);
        assert_eq!(names_for("SubagentHandback"), ["delegate-report-fields"]);
    }

    #[test]
    fn skill_tool_runs_only_the_review_round_check() {
        assert_eq!(names_for("Skill"), ["count-review-rounds"]);
    }

    #[test]
    fn bash_tool_does_not_run_the_delegate_request_check() {
        let bash = names_for("Bash");
        assert!(bash.contains(&"guard-git-stash"));
        assert!(bash.contains(&"guard-git-reset-hard"));
        assert!(!bash.contains(&"delegate-request-fields"));
    }

    #[test]
    fn edit_and_write_tools_run_only_the_generated_file_check() {
        assert_eq!(names_for("Edit"), ["block-claude-generated-write"]);
        assert_eq!(names_for("Write"), ["block-claude-generated-write"]);
    }

    #[test]
    fn other_tools_run_no_rule() {
        assert!(names_for("Read").is_empty());
    }
}
