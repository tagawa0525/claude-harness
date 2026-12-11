---
type: ADR
status: accepted
date: 2026-12-11
requires: []
supersedes: []
superseded-by:
issues: []
description: 配る設定（claude-settings.json）の permissions.defaultMode を auto にし、どの機械でもセッションを auto モードで始める。deny の規則と PreToolUse の hook はそのまま効く
---

# ADR-0115: 配る設定の permissions.defaultMode を auto にし、セッションを auto モードで始める

## 背景

ユーザーが、許可の確認が毎回出て作業が止まるのをわずらわしいと言い、auto モードにするよう指示した（2026-12-10）。
`~/.claude/settings.json` の `defaultMode` を手で `auto` にしても、`settings.json` は claude-setup が `claude-settings.json`
から作り直すので、rebuild のたびに `default` に戻った。2026-12-11、ユーザーが「デフォルトでいいよ」と、配る設定の既定にすると
決めた。

## 検討した案

- A. 配る設定の `defaultMode` を `auto` にする。すべての機械とセッションが auto で始まる
- B. 配る設定は `default` のまま、必要なセッションで Shift+Tab で切り替える。セッションごとに手がかかり、resume でも戻る
- C. 機械ごとに `settings.local.json` で上書きする。機械ごとに手で置き、配る設定と別に管理する

## 決定と理由

A を採る。ユーザーの指示（既定にする）をそのまま満たし、rebuild で戻らない。

### 帰結

- `permissions.deny`（`Bash(sudo:*)`、秘密の置き場の Read）と claude-hooks の PreToolUse の拒否は、auto モードでも効く
- `permissions.allow` に無い操作も、確認なしに進むことがある。止めたい操作は deny か hook に置く
- 確認を求めたいセッションは、Shift+Tab で切り替える

### 確認

rebuild の後、`~/.claude/settings.json` の `permissions.defaultMode` が `auto` で、新しいセッションが auto モードで始まる。
