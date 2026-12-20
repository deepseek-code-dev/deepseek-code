---
name: moved-worktrees-marked-prunable
description: 主仓库和关联 worktree 一起搬迁后，Git 可能把仍在磁盘上的工作区标成 prunable。
---

## Symptom
`git worktree list --porcelain` 显示 `prunable gitdir file points to non-existent location`，但新目录中仍有对应的工作区文件。

## Cause
工作区的 `.git` 文件和主仓库 `.git/worktrees/<id>/gitdir` 分别记录了对方搬迁前的绝对路径。`git worktree prune` 只检查旧路径，不能证明新目录不存在或没有本地改动。

## Fix
先核对两端的旧路径和工作区 ID。在主仓库执行 `git worktree repair <工作区新绝对路径> ...`，再逐个检查分支、合并情况、`git status --short --ignored=matching` 和需要保留的备份。只对确定不再使用的干净工作区执行 `git worktree remove`，不强制删除。

## Verification
Git 2.39.5 修复了 10 个代码工作区和 2 个文档工作区的双向路径。各工作区均可读取实际分支和状态。清理已合并的工作区后，两仓库 `git worktree prune --dry-run --verbose` 均无输出，清理前后的本地分支名和提交 ID 完全一致。
