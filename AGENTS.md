# Workflow

- **No PRs.** Do not open pull requests in this repo unless asked.
- **Worktrees:** Make changes in a git worktree at `~/code/.worktrees/kyto/<branch>`, branched from fresh `main`. Remove after merging with `git worktree remove <path>` then `git worktree prune`. To inspect another branch, add a worktree (never `git show <branch>:<file>`).
- **Local CI:** Run `ci/local.sh` before merging. It mirrors `.github/workflows/ci.yml` (`linux` in Docker via `ci/Dockerfile` + `macos` natively, in parallel). Windows is not covered locally (GitHub CI runs it after push); note when a change is Windows-sensitive.
- **Merge & push:** Merge into local `main` and push `main` only when `ci/local.sh` is green. Commit, merge, push `main`, and tag without asking, then clean up the branch and worktree.
