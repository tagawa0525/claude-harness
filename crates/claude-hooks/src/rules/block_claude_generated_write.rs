//! block-claude-generated-write: ~/.claude の下の、ハーネスから同期されるファイルへの Edit / Write を止める
//!
//! `claude-setup sync` がハーネスの `claude` のソースから ~/.claude の CLAUDE.md、commands、skills、scripts へ
//! 配布する。
//! ここを直接書き換えても、ソースのリポジトリには届かない（skills、scripts、CLAUDE.md は次の同期で上書きもされる）。
//! ~/.claude のほかの場所（settings.json、projects の下のメモリなど）は同期の対象でないので止めない。
//! 見るのは file_path の書き方（`~/`、相対、`..` を字面で解いたもの）だけで、symlinkは辿らない。

use super::Rule;
use crate::input::Input;
use crate::output::Finding;
use crate::shell::Shell;
use std::path::{Component, Path, PathBuf};

pub struct BlockClaudeGeneratedWrite;

impl Rule for BlockClaudeGeneratedWrite {
    fn name(&self) -> &'static str {
        "block-claude-generated-write"
    }

    fn tools(&self) -> &'static [&'static str] {
        &["Edit", "Write"]
    }

    fn check(&self, input: &Input, _shell: &Shell) -> Vec<Finding> {
        let Some(rel) = synced_path(&input.file_path, &input.cwd, &crate::shell::home()) else {
            return Vec::new();
        };
        let home = crate::shell::home();
        let site = std::fs::read_to_string(home.join(".claude").join(SITE_RECORD))
            .ok()
            .map(|text| PathBuf::from(text.trim_end_matches(['\n', '\r'])))
            .filter(|dir| !dir.as_os_str().is_empty());
        let snapshot = Some(home.join(".claude").join(SITE_SNAPSHOT)).filter(|d| d.is_dir());
        let hint = source_hint(&rel, site.as_deref(), snapshot.as_deref());
        vec![Finding::Deny(format!(
            "~/.claude/{rel} は claude-setup sync がソースのリポジトリの claude から配布するファイルの配置先です。ここを書き換えても\
             ソースには届きません。ソースのリポジトリ（{hint}）の worktree で直してください。\
             直すものが自分の作業の範囲外なら、直す内容を報告に書いてください。"
        ))]
    }
}

/// claude-setup sync が記録した環境の層のパス（~/.claude の下。1 行）
const SITE_RECORD: &str = ".claude-sync-site";

/// claude-setup sync が配布した層のコピー（~/.claude の下。記録した層の clone なら origin のコミットの内容）
const SITE_SNAPSHOT: &str = ".claude-sync-site-snapshot";

/// rel を直すソースの場所。環境の層（site）が配布したファイルは層を示す（共通のハーネスは public で、層の環境に固有の
/// 文を置かない）。CLAUDE.md は共通の分と層の分をつなげたものなので両方を示す
/// snapshot は同期が配布した層のコピー（clone の作業ツリーが origin より遅れていても、配布したスキルを層のものと分かる）
fn source_hint(rel: &str, site: Option<&Path>, snapshot: Option<&Path>) -> String {
    let common = format!("claude-harness の claude/{rel}");
    let Some(site) = site else {
        return common;
    };
    // skills と scripts は、いちばん上の名前（スキルのディレクトリ）が層にあれば層のもの（新しく作るファイルも層で直す）
    let unit: String = rel.splitn(3, '/').take(2).collect::<Vec<_>>().join("/");
    // 同期が層から配布するのは CLAUDE.md、skills、scripts だけ（commands は層にあっても配布しない）
    if rel != "CLAUDE.md" && !(unit.starts_with("skills/") || unit.starts_with("scripts/")) {
        return common;
    }
    let delivered = snapshot.is_some_and(|s| s.join("claude").join(&unit).exists());
    if !site.join("claude").join(&unit).exists() && !delivered {
        return common;
    }
    let layer = format!("環境の層の {}", site.join("claude").join(rel).display());
    if rel == "CLAUDE.md" {
        format!("共通の分は {common}、環境の層の分は {layer}")
    } else {
        layer
    }
}

/// 同期で配布されるもの（`claude-setup sync` の対象）。~/.claude の直下の名前
const SYNCED: [&str; 4] = ["CLAUDE.md", "commands", "skills", "scripts"];

/// path が ~/.claude の同期されるものの下なら、~/.claude からの相対パス。`~/` は home、相対は cwd からとし、
/// `.` と `..` は字面で解く
fn synced_path(path: &str, cwd: &Path, home: &Path) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let full = match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => cwd.join(path),
    };
    let mut norm = PathBuf::new();
    for c in full.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                norm.pop();
            }
            c => norm.push(c),
        }
    }
    let rel = norm.strip_prefix(home.join(".claude")).ok()?;
    let first = rel.components().next()?.as_os_str().to_str()?;
    SYNCED
        .contains(&first)
        .then(|| rel.to_string_lossy().replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deny(path: &str) -> bool {
        let raw = serde_json::json!({
            "tool_name": "Edit",
            "tool_input": {"file_path": path},
            "cwd": "/work/repo",
        })
        .to_string();
        let input = Input::parse(&raw).unwrap();
        !BlockClaudeGeneratedWrite
            .check(&input, &Shell::parse(""))
            .is_empty()
    }

    fn home() -> String {
        crate::shell::home().display().to_string()
    }

    #[test]
    fn synced_paths_under_the_claude_directory_are_denied() {
        let h = home();
        for p in [
            format!("{h}/.claude/skills/delegate/SKILL.md"),
            format!("{h}/.claude/scripts/gh-wait-review.sh"),
            format!("{h}/.claude/CLAUDE.md"),
            format!("{h}/.claude/commands/x.md"),
            "~/.claude/skills/x/SKILL.md".to_string(),
            format!("{h}/.claude/skills/../scripts/a.sh"),
            format!("{h}/.claude/bin/../CLAUDE.md"),
        ] {
            assert!(deny(&p), "{p}");
        }
    }

    #[test]
    fn a_file_the_site_delivered_points_to_the_site_not_the_common_harness() {
        let site =
            std::env::temp_dir().join(format!("generated-write-site-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site);
        std::fs::create_dir_all(site.join("claude/skills/run")).unwrap();
        std::fs::write(site.join("claude/skills/run/SKILL.md"), "x").unwrap();
        std::fs::write(site.join("claude/CLAUDE.md"), "x").unwrap();
        let from_site = source_hint("skills/run/SKILL.md", Some(&site), None);
        let common = source_hint("skills/delegate/SKILL.md", Some(&site), None);
        let claude_md = source_hint("CLAUDE.md", Some(&site), None);
        // 層のスキルに新しく作るファイルも、層を示す
        let new_in_site = source_hint("skills/run/notes.md", Some(&site), None);
        // clone の作業ツリーに無くても、同期が配布したコピー（origin のコミット）にあれば層のもの
        let snapshot = site.join("snapshot");
        std::fs::create_dir_all(snapshot.join("claude/skills/pushed")).unwrap();
        let pushed = source_hint("skills/pushed/SKILL.md", Some(&site), Some(&snapshot));
        let _ = std::fs::remove_dir_all(&site);
        assert!(from_site.contains("環境の層"), "{from_site}");
        assert!(new_in_site.contains("環境の層"), "{new_in_site}");
        assert!(pushed.contains("環境の層"), "{pushed}");
        // commands は同期が層から配布しないので、層にあっても共通のハーネスを示す
        std::fs::create_dir_all(site.join("claude/commands")).unwrap();
        std::fs::write(site.join("claude/commands/c.md"), "x").unwrap();
        let command = source_hint("commands/c.md", Some(&site), None);
        assert!(command.contains("claude-harness"), "{command}");
        assert!(!from_site.contains("claude-harness"), "{from_site}");
        assert!(
            common.contains("claude-harness の claude/skills/delegate/SKILL.md"),
            "{common}"
        );
        // CLAUDE.md は共通の分と層の分をつなげたもの
        assert!(claude_md.contains("claude-harness"), "{claude_md}");
        assert!(claude_md.contains("環境の層"), "{claude_md}");
        assert!(source_hint("CLAUDE.md", None, None).contains("claude-harness"));
    }

    #[test]
    fn other_paths_are_allowed() {
        let h = home();
        for p in [
            format!("{h}/.claude/settings.json"),
            format!("{h}/.claude/projects/-x/memory/a.md"),
            format!("{h}/.claude/plans/p.md"),
            format!("{h}/.claude-other/skills/a.md"),
            format!("{h}/nix/claude-harness/claude/skills/a/SKILL.md"),
            "/work/repo/.claude/skills/a.md".to_string(),
            "relative/skills/a.md".to_string(),
            String::new(),
        ] {
            assert!(!deny(&p), "{p}");
        }
    }

    #[test]
    fn the_message_holds_for_every_synced_place() {
        let h = home();
        for place in SYNCED {
            let raw = serde_json::json!({
                "tool_name": "Edit",
                "tool_input": {"file_path": format!("{h}/.claude/{place}/x")},
                "cwd": "/work/repo",
            })
            .to_string();
            let input = Input::parse(&raw).unwrap();
            let f = BlockClaudeGeneratedWrite.check(&input, &Shell::parse(""));
            let [Finding::Deny(msg)] = f.as_slice() else {
                panic!("{place}")
            };
            // commands は同期が既存のファイルを上書きしない。全部に真な文だけを言う
            assert!(!msg.contains("上書き"), "{place}: {msg}");
            assert!(
                msg.contains(&format!("claude-harness の claude/{place}")),
                "{msg}"
            );
        }
    }
}
