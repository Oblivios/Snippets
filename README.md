# Snippets

Type a short code anywhere, get the full text. Snippets is a small text expander for
Windows and Linux (Wayland and X11), written in Rust. It runs in the background and works
in any program: chat boxes, mail, editors, terminals.

![Typing ".ty" writes a full sentence; "See you" then Ctrl+Space opens the list](docs/demo.gif)

## What it does

| You type | You get |
|---|---|
| `.ty` | the snippet's full text, pasted in one go |
| `.sih` then a space | `.sig`'s text: a trigger one slip away is guessed (a key beside the right one, two letters swapped, a letter doubled or missing). File types and domain endings like `.py` or `.fr` are left alone |
| `See you` then Ctrl+Space | the snippet whose text starts like that. When several match, hold Ctrl: a list opens, Space moves down, Shift+Space up, letting go of Ctrl writes the one lit, Esc writes nothing |
| Ctrl+Space again, straight after | the next match in its place |
| `..help` | the list of every snippet, with a search box. Arrows or mouse, Enter writes it |
| Backspace right after a snippet | what you had typed comes back (after a one-line text with no emoji) |

A trigger only fires at the start of a word, so `main.ty` stays `main.ty` (after a click or
an arrow key Snippets no longer knows what is before the caret, so there it does fire). What
your clipboard held is put back after each paste: text, pictures and files, up to 64 MB on
Windows and 32 MB on Linux (past that, what is too big is lost). On Windows and KDE the
pasted text stays out of the clipboard history.

## Install

Download the archive for your system from the
[Releases](https://github.com/Oblivios/snippets/releases) page, or build from source
(needs [Rust](https://rustup.rs)).

### Windows

Unzip the archive in a folder where it can stay (the program is copied into `bin\` beside
the script), then in that folder:

    powershell -ExecutionPolicy Bypass -File install.ps1

From a clone of this repository the same command builds it first. Options:

    install.ps1 -Config <file>    use another settings file
    install.ps1 -DryRun           say which settings file it would use, change nothing
    install.ps1 -Uninstall        stop it and stop starting it

Snippets is kept running by a scheduled task named `Snippets` that checks every minute
and does nothing when it is already up. No administrator rights are needed. Windows that
run as administrator cannot receive text from it (Windows forbids that).

**Quit** in the tray menu keeps it stopped, also after a restart. To start it again, run
`install.ps1` again, or `bin\snippets.exe settings` and the page's **Start** button.

The programs are not signed, so Windows may warn about the download. Each release has a
`SHA256SUMS` file to check it against; or build it from source.

### Linux

    tar xf snippets-*-linux-x86_64.tar.gz
    cd snippets-*-linux-x86_64
    ./install.sh

The program in the archive is for 64-bit Intel and AMD processors and needs glibc 2.35 or
later: Ubuntu 22.04, Debian 12, or anything newer (`ldd --version` tells yours). On an
older system or another processor, build from source.

From a clone of this repository `./install.sh` builds it first. Options:

    ./install.sh --config <file>   use another settings file
    ./install.sh --dry-run         say what it would do, change nothing
    ./install.sh --uninstall       remove what the install added (your settings stay)
    ./install.sh --no-build        install the program already built

It installs `~/.local/bin/snippets`, a systemd user service that starts it with the
desktop (and again if it fails), and a "Snippets" menu entry that opens the settings.
An update without `--config` keeps the settings file the service already uses.

#### Keyboard rights

Snippets reads the keyboard from the kernel (`/dev/input`) and types through a virtual
keyboard (`/dev/uinput`). The install adds your user to the group `input` and lets that
group use `/dev/uinput` (it asks for sudo once). Be aware: from then on any program you
run can read every key you type, not only Snippets.

**Log out and back in once after the install.** The new group counts from the next login,
and Snippets then starts by itself.

To use it at once without logging out:

    sudo setfacl -m u:$USER:rw /dev/uinput /dev/input/event*
    systemctl --user start snippets

That access lasts until the next reboot (by then the group does the job). If `setfacl` is
missing: `sudo apt install acl`.

## Settings

Right-click the tray icon and choose **Settings...**, open "Snippets" from the menu, or
run `snippets settings`. A page opens in your browser with every snippet (triggers, text,
a note, how often it was used), the settings, and a "Try it" box. Save keeps a version;
Undo and Redo walk the saved versions.

Everything lives in one JSON file, which you can also edit by hand (Snippets reads it
again within two seconds of a change):

- Windows: `%APPDATA%\Snippets\snippets.json`
- Linux: `~/.config/snippets/snippets.json` (or `$XDG_CONFIG_HOME/snippets/snippets.json`)

`--config <file>` or the `SNIPPETS_CONFIG` variable point it elsewhere. The first run
writes three example snippets. If the file is broken, Snippets keeps the last good version
and the page says so.

Settings worth knowing:

- `expand`: `instant` writes as soon as the trigger is typed (waiting `prefix_wait_ms`
  when the trigger is also the start of a longer one); `space` waits for a space, Tab or
  Enter.
- `prefix`: the misclick guess only looks at words that start with it (`.`).
- `complete_shortcut`: `ctrl+space` by default. Taken only when something matches;
  otherwise the key goes to the program as usual.
- `newline`: how a line break is typed when the text cannot be pasted, `shift+enter` (chat
  boxes) or `enter`.
- `skip_apps`: programs Snippets leaves alone (see below).
- Linux only: `keyboard_layout` (empty: the desktop's), `shift_paste_apps` (terminals,
  which paste with Ctrl+Shift+V), `always_shift_paste`, `grab_keyboard`.

### Remote desktops and virtual machines

Keys typed into a remote-desktop or virtual-machine window are meant for the other
computer, so Snippets leaves those programs alone: no expansion, no shortcut. The default
`skip_apps` list covers RustDesk, Remote Desktop, TeamViewer, AnyDesk, Parsec, VNC viewers,
VirtualBox, Hyper-V, VMware, Remmina, KRDC, FreeRDP, virt-viewer, GNOME Connections and
QEMU. Add the program's file name to the list for any other one. Run Snippets inside the
remote or virtual machine instead if you want it there.

## Privacy

- Snippets reads every key you type, in every program: that is how it sees a trigger. Keys
  are handled on your computer only.
- It keeps the last 600 characters at most, in memory. They no longer count after a click, a
  change of window or text box, or two minutes without a key (they are cleared at the next
  key). It never writes what you type to a file or a log.
- It does not know a password field from another one: a password that holds a trigger at the
  start of a word gets the snippet's text, and a word one slip from two triggers shows in the
  list. Pick triggers no password of yours holds, or name your password manager in
  `skip_apps`. Windows keeps its own sign-in and administrator prompts away from it.
- While it pastes, the snippet is on the clipboard for a moment: any program that reads the
  clipboard can read it.
- Nothing is sent anywhere. There are no accounts, no telemetry and no update checks.
- The only network use is the settings page: a small server on `127.0.0.1` (this computer
  only), with a random token in its address, that refuses requests from other web pages.
  It stops after 10 minutes without use.
- Files, all in the settings folder and none encrypted: your snippets (`snippets.json`), the
  last 100 saved versions (`history`, `redo`: a snippet you delete stays there), how often and
  when each was last used (`stats.json`), pictures of the list for the settings page
  (`.cache`), whether it runs and since when (`state.json`, `stopped`), window sizes
  (`ui.json`, `page.json`), the settings page's address while it is open
  (`page-server.json`), and the last error that stopped it (`crash.txt`).

## Linux notes

- Snippets holds the keyboards while it runs and passes every key on at once through its
  own virtual keyboard: that is how Ctrl+Space and the list's keys stay out of the program.
  If it ever hangs for 4 seconds it exits, which gives the keyboards back, and the service
  starts it again. With `grab_keyboard` off every key reaches the program first: Snippets
  still writes, but Ctrl+Space also goes to the program, Enter never writes a snippet, and
  a key typed right after a trigger can land before the text.
- Terminals paste with Ctrl+Shift+V. Which program is in front is known on X11, KDE Plasma,
  Sway and Hyprland, and on GNOME Wayland through accessibility (AT-SPI) for the programs
  that support it. Where nothing says, `always_shift_paste` pastes with Ctrl+Shift+V
  everywhere.
- On GNOME the tray icon needs the AppIndicator extension; without it, use the menu entry.
- The Ctrl+Space list opens under the caret on X11 when the program reports its caret
  through accessibility; elsewhere it opens in the middle of the screen.

## Tested on

- Windows 11, in daily use.
- A real Ubuntu PC.
- Kubuntu 26.04 (KDE Plasma, Wayland and X11) and Ubuntu 26.04 (GNOME, Wayland), in
  virtual machines.

Known limits:

- The caret position for the list in Qt and Chromium programs on Linux is untested (they
  report it only with accessibility turned on).
- Sway and Hyprland support is written but untested.

## Command line

    snippets [--config <file>]                       run
    snippets [--config <file>] settings              open the settings page [--no-browser]
    snippets [--config <file>] --check               is the file valid (JSON answer)
    snippets [--config <file>] --resolve "<typed>"   what would happen (JSON answer)
    snippets [--config <file>] --shot list --out <png>   draw the list to a picture

On Windows the program is `snippets.exe`.

## Building

    cargo build --release

Windows builds with Rust 1.78 or later. Linux needs Rust 1.89 or later and no development
packages: every Linux library is pure Rust or loaded at run time. `cargo test` runs the
typing logic on any system.

The code: `engine.rs` decides what a typed text becomes; `core/` is the typing logic (key
events in, actions out, on any system); `app.rs`, `clip.rs`, `inject.rs`, `popup.rs` and
`draw.rs` are the Windows side; `linux/` is the Linux side; `settings.rs` and `settings/`
the settings page; `config.rs` the settings file.

## Thanks

Thanks to [davidondrej](https://github.com/davidondrej) for the idea that inspired this project.

## Licence

MIT, see [LICENSE](LICENSE). The programs in the releases hold other people's code, under the
licences in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).
