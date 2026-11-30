# Boot animation preview

A page that plays the waiting window's boot animation from `dsa/host/core/assets/boot-animation.json`,
with the same rules the host core draws it by (`engine.js` here, `boot_animation.rs` in core).
Edit the JSON beside it and the animation changes as you type.

## Open it

The page reads the file from `../../assets/`, so the server's root is `dsa/host/core`. From this
folder:

```sh
uv run python -m http.server 8000 --directory ../..
```

Then open <http://localhost:8000/tools/boot-animation-preview/> in a browser. Opening
`index.html` from the disk does not work, because a browser does not let a page read files
beside it; the page then says so, and you can paste the JSON into the editor instead.

## What it has

- Play and pause (space), one frame back and on (the arrow keys), a timeline with the current
  time, and the speed.
- The light and dark themes, the window's size in DIPs and its DPI. The canvas has the pixels a
  window of that size has at that DPI, as the host draws it. Zoom enlarges it to look closely.
- "Animations off" shows what a host shows when the user turned animations off: the first
  frame, still, and no frame timer.
- The editor: every change is read and checked as you type. An error says which key is wrong
  and why, and the last valid version keeps playing until it is fixed.

## Bring an edit into the repository

1. Press "Copy JSON" (or "Download") once the editor says the file is valid.
2. Replace the contents of `dsa/host/core/assets/boot-animation.json` with it, and commit.
3. The host core embeds the file when it is built, so the next build of every host shows the
   change. Its tests check that the file reads and that every key is valid.

An edit that only changes numbers needs nothing else. A new kind or a new rule changes
`engine.js` and `boot_animation.rs` together, in the same commit, and the core test
`fr7_boot_animation_matches_the_preview` is written down again from the preview's numbers.
The format of the file is described in `dsa/host/core/assets/boot-animation.md`.
