# terminal_polyfill

terminal_polyfill runs your shell on a pseudo-terminal of its own and passes everything through to your real terminal, except the escape sequences that terminal can't handle, which it carries out itself:

- **OSC 52** (copy to the clipboard), so a copy from nvim, tmux, Claude Code or a remote host over SSH reaches your clipboard.
- **OSC 777;notify** (desktop notification), so a program, such as a Claude Code hook, can pop a notification from wherever it runs.

It's for terminals that lack them: macOS Terminal.app, and VTE terminals such as Ptyxis and GNOME Terminal. Terminals that handle both themselves, such as Ghostty, don't need it.

## Usage

```sh
terminal_polyfill            # runs $SHELL
terminal_polyfill zsh -l     # runs any program
```

The program sees `TERM_POLYFILL=1`, so a shell's startup can wrap itself once and not again:

```zsh
if [[ -o interactive && -t 0 && -z $TERM_POLYFILL ]] && (( $+commands[terminal_polyfill] )); then
    exec terminal_polyfill zsh
fi
```

terminal_polyfill exits with the program's exit status.

## Install

Rust's stable toolchain is required.

```sh
cargo install --locked --git https://github.com/regulad/terminal_polyfill
```

## How it works

- **Pass-through:** the program runs on a pseudo-terminal ([portable-pty](https://crates.io/crates/portable-pty)). Your keystrokes go to it unchanged, with your terminal in raw mode, and window size changes follow it.
- **Scanning:** the program's output goes through a streaming scanner (`src/osc.rs`) that recognizes OSC sequences ended by either BEL or ST, even split across reads. Anything that isn't one of the two sequences above reaches your terminal byte for byte, other OSCs included.
- **Clipboard:** an OSC 52 copy is decoded and put on the clipboard with [arboard](https://crates.io/crates/arboard): the general pasteboard on macOS, and the clipboard over Wayland's data-control protocol or X11 on Linux. The selection the sequence names (clipboard, primary, ...) is ignored. A clipboard read (`?`) is swallowed and not answered.
- **Notifications:** an OSC 777 notification (`ESC ] 777 ; notify ; <title> ; <body>`) is shown with [notify-rust](https://crates.io/crates/notify-rust): through the desktop's notification server over D-Bus on Linux, and as Terminal.app's own on macOS. Other OSC 777 forms pass through.
- Both run on a worker thread, so a slow clipboard or notification server never holds up output.

## Limitations

- macOS and Linux only for now. On Windows, Windows Terminal handles OSC 52 itself, and OSC 777 from version 1.26.
- A program that has to *read* the clipboard through OSC 52 gets no answer.
- Output ends when the program and everything it started have closed the terminal, so a background job that keeps it open keeps terminal_polyfill running.

## Prior art

A search on 2026-11-25 found pseudo-terminal shims for OSC 52 only, none for OSC 777:

- [roy2220/osc52pty](https://github.com/roy2220/osc52pty) (Go), for Terminal.app, and its forks, among them [regulad/osc52pty](https://github.com/regulad/osc52pty), which this replaces. Its pattern matcher (`parser.go`) recognized one fixed prefix ended by BEL, and it piped copies to the platform's clipboard tool.
- [casaroli/osc52pty](https://github.com/casaroli/osc52pty) (zsh and C), macOS only.
- [A Python wrapper around `script(1)`](https://h4o.dev/dlog/2026-06-14-osc52-wrapper-script-for-unsupported-terminals), for VTE terminals.
- Grok CLI's experimental [`grok wrap`](https://docs.x.ai/build/cli/terminal-support), which wraps one command, not a shell.

VTE itself has declined OSC 52 ([GNOME/vte#2495](https://gitlab.gnome.org/GNOME/vte/-/issues/2495)).

## Licence

terminal_polyfill is free software: you can redistribute it and/or modify it under the terms of the GNU Affero General Public License as published by the Free Software Foundation, either version 3 or (at your option) any later version. See [LICENSE.md](LICENSE.md).
