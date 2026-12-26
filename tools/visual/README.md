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
App        Kind     Mismatch Recorded Delta Changed Status
ElementWeb browser  6.01%    6.01%    0.00  1834    OK
Cinny      browser  0.42%    0.42%    0.00  210     OK
Actual     browser  0.69%    0.69%    0.00  5312    OK
Bruno      baseline 0.00%    0.00%    0.00  12      MOVED
...
```

- **Mismatch**: the share of pixels that count. The difference of each pixel, per channel, is turned into luminance
  (Pillow's `convert("L")`: 0.299 red, 0.587 green, 0.114 blue), and a pixel counts when that is over 24 of 255. So a
  change on one channel alone must be large to count: 82 levels of red, 42 of green or 215 of blue (measured with
  `pixdiff.py`). A 25-level change on red reads `0.00%`. The red paint in `<App>-diff.png` uses the same mask.
- **Changed**: the number of pixels that differ from the reference at all, on any channel, with no threshold. It is
  exact: one pixel one level off is `1` while **Mismatch** reads `0.00%`. Every app shows it. Only a `baseline` can
  fail on it (`MOVED`). It exists because **Mismatch** cannot see a small change: a few pixels, or a change under the
  levels above.
  A `browser` reference is the browser's own render, which Ract does not match pixel for pixel, so its count is
  information only.
- **Recorded**: the score last accepted, in `refs/scores.json`. **Delta** is the change since.
- **Status**:
  - `WORSE` when the score grew by more than `-Tolerance` points (0.10 by default): the script exits 1.
  - `BETTER` when it fell by as much. `OK` otherwise.
  - `MOVED` (`baseline` only, once a count is recorded): **Changed** is not the count recorded under `_changed` in
    `refs/scores.json`. The script exits 1, as for `WORSE`. With no recorded count for the app, `MOVED` is not set.
  - `NEW`: the app has no recorded score yet.
  - `SIZE`: the capture is not the size of its reference, so nothing is compared and the script exits 1. A browser
    reference is regenerated with `ref-shot.py`; a baseline is recreated with `-Accept`.
  - `ACCEPTED` (only with `-Accept`): a baseline had no reference, or one of another size, so its capture became the
    reference.
- `target/visual/<App>.png` is the app's client area (the Ract window without its frame): 1280x800 at 100% scale,
  1600x1000 on a display at 125%. `target/visual/<App>-diff.png` is the reference with each differing pixel painted
  red. Look at the diff of any app that is not `OK`.

Options: `-Apps ElementWeb,Cinny` runs some apps only, `-Exe <runner.exe>` tests another build (a worktree's),
`-Out <dir>` moves the outputs. Each app is run and captured once.

Windows run off-screen (`RACT_OFFSCREEN=1` opens them far off the desktop, unactivated, out of the taskbar and cloaked,
so that a remote desktop does not show them). They are
captured with `PrintWindow` on the client area only, so the desktop stays usable and nothing else on screen is captured.
Each app gets 15 seconds to load before its capture (`-Seconds` of `shot.ps1`). Each run kills only the process it
started.

A capture is kept only when the next one, 250 ms later, is the same picture and it is not one colour all over. When
that does not happen within 60 seconds (`-SettleSeconds`) and at least 8 tries, the check stops with `capture did not
settle` (the last capture is left in `<App>.png.unsettled.png`): the capture
failed, and no score is given. The capture reads the window's own GDI surface (`PrintWindow` without
`PW_RENDERFULLCONTENT`), so it is for the GDI runner: the compositor's copy of an off-screen window can hold only the
top of a frame, the rest white.

## When the change is intended

A change that is meant to move pixels (a fix that brings a page closer to the browser, or a deliberate visual change):

```powershell
./tools/visual/check.ps1 -Accept
```

This records the new scores. For `baseline` apps it also makes the capture the reference, and it does so when the
reference is missing or of another size. It records their changed count too, under `_changed` in `refs/scores.json`:
0, since the capture is then the reference. Commit `refs/` with the change, and say in the commit which apps moved and why.

## References

`apps.json` lists the apps, where their bundle is, and their reference:

- **browser**: captured from the app's real web build in Edge, at the Ract window's geometry (1280x800 CSS px at
  100% = 1280x800 device px, the default `--scale 1.0` of `ref-shot.py`; `--scale 1.25` gives 1600x1000 for a display
  at 125%), with `ref-shot.py`. This is the truth: the score is how far Ract is from the browser.
  `refShot` in `apps.json` says how each one was made. Regenerate one only when the app itself changes.
- **baseline**: a Ract capture accepted as correct, for apps with no web build (Heroic and Bruno need Electron; Notely
  has none). Its score is 0 when accepted, so any number later is what a change moved. Heroic and Notely are captured
  on their first-run screens (consent dialog, onboarding tour).
  Bruno is captured on the empty default workspace, which its preload stub opens in place of Electron's main process.
   That baseline only guards against movement: it has not been compared with a browser.

Adding an app: add it to `apps.json`, make its reference (browser if it has a web build), run `-Accept`.

## Tools

| File | Does |
|---|---|
| `check.ps1` | Runs every app, diffs it, prints the table, records scores with `-Accept`. |
| `shot.ps1` | Runs one app off-screen and saves a PNG of its client area: `-Exe -Css -Js -Title -Out [-Log] [-Seconds] [-SettleSeconds]`. |
| `pixdiff.py` | `python pixdiff.py <client.png> <reference.png> <prefix>`: no alignment, the sizes must match; writes `<prefix>-diff.png` and prints `mismatch=` and `changed=`. |
| `ref-shot.py` | `python ref-shot.py <url> <out.png> [settle_ms] [text to click] [--scale f]`: a browser reference (`--scale` defaults to 1.0; 1.25 for a 125% display). |
| `coi-server.py` | `python coi-server.py <port> <dir>`: a static server with the cross-origin isolation headers Actual needs. |
| `preloads/` | Host-side stubs that Electron apps need to boot (passed as `RACT_PRELOAD`). |

Requires Python with Pillow and Playwright (Edge channel).
