# Visual check

Measures how much each app rendered by Ract differs from its reference, pixel by pixel. Every change to the engine
runs it, so a change that moves something on screen is seen before it lands (see `CLAUDE.md`).

## Run it

```powershell
# from core/: build the GDI runner once per change
$env:RUSTFLAGS='-C link-arg=/STACK:16777216'; cargo build --manifest-path ../apps/ract-runner/Cargo.toml --release --no-default-features --features backend-win32-gdi --target-dir ./target
./tools/visual/check.ps1
```

```
App        Kind     Mismatch Recorded Delta Status
ElementWeb browser  0.47%    0.47%    0.00  OK
Cinny      browser  1.04%    1.04%    0.00  OK
...
```

- **Mismatch**: the share of pixels that differ from the reference by more than 24 of 255 on a channel.
- **Recorded**: the score last accepted, in `refs/scores.json`. **Delta** is the change since.
- **Status**: `WORSE` when the score grew by more than `-Tolerance` points (0.10 by default): the script exits 1.
  `BETTER` when it fell by as much. `OK` otherwise.
- `target/visual/<App>-diff.png` is the reference with each differing pixel painted red. `<App>-client.png` is the
  Ract capture aligned to it. Look at the diff of any app that is not `OK`.

Options: `-Apps ElementWeb,Cinny` runs some apps only, `-Exe <runner.exe>` tests another build (a worktree's),
`-Out <dir>` moves the outputs.

Windows run off-screen (`RACT_OFFSCREEN=1` opens them far off the desktop, unactivated and out of the taskbar) and are captured with `PrintWindow`, so the desktop stays usable and
nothing else on screen is captured. Each run kills only the process it started.

## When the change is intended

A change that is meant to move pixels (a fix that brings a page closer to the browser, or a deliberate visual change):

```powershell
./tools/visual/check.ps1 -Accept
```

This records the new scores. For `baseline` apps it also makes the new capture the reference. Commit `refs/` with the
change, and say in the commit which apps moved and why.

## References

`apps.json` lists the apps, where their bundle is, and their reference:

- **browser**: captured from the app's real web build in Edge, at the Ract window's geometry (1280x800 CSS px at
  125% = 1600x1000 device px), with `ref-shot.py`. This is the truth: the score is how far Ract is from the browser.
  `refShot` in `apps.json` says how each one was made. Regenerate one only when the app itself changes.
- **baseline**: a Ract capture accepted as correct, for apps with no web build (Heroic and Bruno need Electron; Notely
  has none). Its score is 0 when accepted, so any number later is what a change moved.

Adding an app: add it to `apps.json`, make its reference (browser if it has a web build), run `-Accept`.

## Tools

| File | Does |
|---|---|
| `check.ps1` | Runs every app, diffs it, prints the table, records scores with `-Accept`. |
| `shot.ps1` | Runs one app off-screen and saves a PNG of its window: `-Exe -Css -Js -Title -Out [-Log] [-Seconds]`. |
| `pixdiff.py` | `python pixdiff.py <window.png> <reference.png> <prefix>`: aligns, writes the diff, prints the score. |
| `ref-shot.py` | `python ref-shot.py <url> <out.png> [settle_ms] [text to click]`: a browser reference. |
| `coi-server.py` | `python coi-server.py <port> <dir>`: a static server with the cross-origin isolation headers Actual needs. |
| `preloads/` | Host-side stubs that Electron apps need to boot (passed as `RACT_PRELOAD`). |

Requires Python with Pillow and Playwright (Edge channel).
