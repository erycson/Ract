# Ract core

## Visual check: required for every change

Every change to the engine (CSS, layout, paint, renderer, text, fonts, JS bridge) runs the visual check before it is
committed, and the result goes in the report: `tools/visual/check.ps1`, documented in `tools/visual/README.md`.

1. Build the GDI runner from `core/target` (command in the README), then run `./tools/visual/check.ps1`.
2. Report the table: each app's mismatch and its delta.
3. A `WORSE` app blocks the commit. Open `target/visual/<App>-diff.png`, find what moved, fix it.
4. If pixels moved on purpose, run `-Accept`, commit `tools/visual/refs/` with the change, and say in the commit
   which apps moved and why.
5. A subagent working in a worktree runs the check with its own runner: `-Exe <worktree target>\release\ract-runner.exe`.

For debugging a single page, `pixdiff.py` and `ref-shot.py` work on their own (see the README).
