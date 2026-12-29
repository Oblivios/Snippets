#!/usr/bin/env bash
# Build Snippets, install it for this user, and make Linux keep it running.
#
#   ./install.sh                     build, install, start
#   ./install.sh --config <file>     use this settings file
#   ./install.sh --dry-run           say what would be done, change nothing
#   ./install.sh --uninstall         stop it and remove what the install added
#   ./install.sh --no-build          install target/release/snippets as it is
#
# From a release archive (the snippets program beside this script, no Cargo.toml) nothing
# is built: that program is the one installed.
#
# Without --config an update keeps the settings file the installed service already uses.
# Only a first install, or a service without --config, uses the standard file,
# ~/.config/snippets/snippets.json, written with three examples the first time.
#
# What it changes:
#   ~/.local/bin/snippets                          the program
#   ~/.config/systemd/user/snippets.service        starts it with the desktop, again if it fails
#   ~/.local/share/applications/snippets.desktop   "Snippets" in the menu opens the settings page
#   with sudo, once:
#   /etc/udev/rules.d/60-snippets-uinput.rules     group input may use /dev/uinput (to type)
#   /etc/modules-load.d/snippets-uinput.conf       loads uinput at boot
#   your user joins the group "input"              to read the keyboard and the mouse
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bin="$HOME/.local/bin/snippets"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
unit="$unit_dir/snippets.service"
desktop="${XDG_DATA_HOME:-$HOME/.local/share}/applications/snippets.desktop"
state_dir="${XDG_DATA_HOME:-$HOME/.local/share}/snippets"
rule=/etc/udev/rules.d/60-snippets-uinput.rules
modules=/etc/modules-load.d/snippets-uinput.conf
user="$(id -un)"

config=""
dry=0
uninstall=0
build=1
while [ $# -gt 0 ]; do
    case "$1" in
        --config) config="${2:?--config needs a file}"; shift 2 ;;
        --config=*) config="${1#--config=}"; shift ;;
        --dry-run) dry=1; shift ;;
        --uninstall) uninstall=1; shift ;;
        --no-build) build=0; shift ;;
        -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

# A release archive: the program comes built, beside this script.
if [ -f "$root/Cargo.toml" ]; then
    src="$root/target/release/snippets"
else
    src="$root/snippets"
    build=0
fi

say() { printf '%s\n' "$*"; }
run() {
    if [ "$dry" = 1 ]; then say "  would run: $*"; else "$@"; fi
}

# The settings file the installed service already passes with --config ("" when none).
service_config() {
    [ -f "$unit" ] || return 0
    sed -n 's/^ExecStart=.*--config \(".*"\|[^ ]*\).*/\1/p' "$unit" | head -n1 | sed 's/^"\(.*\)"$/\1/'
}

if [ "$uninstall" = 1 ]; then
    say "Stopping Snippets and removing it."
    run systemctl --user disable --now snippets.service 2>/dev/null || true
    run rm -f "$unit" "$desktop" "$bin"
    run systemctl --user daemon-reload || true
    added_group=0
    [ -f "$state_dir/added-to-input-group" ] && added_group=1
    if [ -f "$rule" ] || [ -f "$modules" ] || [ "$added_group" = 1 ]; then
        say "Removing the uinput rule$( [ "$added_group" = 1 ] && printf ' and your membership of the group input (added by the install)') (sudo):"
        script="rm -f '$rule' '$modules'; udevadm control --reload-rules || true"
        if [ "$added_group" = 1 ]; then script="$script; gpasswd -d '$user' input || true"; fi
        run sudo sh -c "$script"
        run rm -f "$state_dir/added-to-input-group"
    fi
    say "Done. Your settings file is left where it is."
    exit 0
fi

# Which settings file: the one given, else the one the service already uses, else the
# standard one (the program writes it on its first run).
if [ -n "$config" ]; then
    config="$(realpath -m "$config")"
    why="given with --config"
else
    kept="$(service_config)"
    if [ -n "$kept" ]; then
        config="$kept"
        why="kept from the installed Snippets service"
    elif [ -f "$unit" ]; then
        why="the installed service uses the standard file"
    else
        why="first install: the standard file"
    fi
fi
shown="${config:-${XDG_CONFIG_HOME:-$HOME/.config}/snippets/snippets.json}"
say "Settings file: $shown ($why)"

cat <<EOF

Snippets reads the keyboard itself (it works the same on Wayland and X11 that way).
For that, your user joins the group "input", and that group may use /dev/uinput.
Be aware: from then on ANY program you run as $user can read every key you type
(passwords included) and type keys, not only Snippets. Snippets never sends anything
anywhere; the only network it uses is its settings page, on this computer only.

EOF
if [ "$dry" = 1 ]; then
    say "Dry run: nothing changed. Steps that would run:"
fi

if [ "$build" = 1 ]; then
    if [ "$dry" = 0 ] && ! command -v cargo >/dev/null; then
        say "cargo not found: install Rust from https://rustup.rs, then run this again." >&2
        exit 1
    fi
    say "Building..."
    run cargo build --release --manifest-path "$root/Cargo.toml"
fi
if [ "$dry" = 0 ] && [ ! -x "$src" ]; then
    say "$src is missing: build it first (cargo build --release)." >&2
    exit 1
fi

# One sudo for the system part, only if something is missing.
need_root=""
[ -f "$rule" ] || need_root=1
[ -f "$modules" ] || need_root=1
in_group=0
if id -nG "$user" | tr ' ' '\n' | grep -qx input; then in_group=1; fi
[ "$in_group" = 1 ] || need_root=1
if [ -n "$need_root" ]; then
    say "Setting up the permissions (sudo asks for your password once):"
    script="printf '%s\n' 'KERNEL==\"uinput\", SUBSYSTEM==\"misc\", GROUP=\"input\", MODE=\"0660\", OPTIONS+=\"static_node=uinput\"' > '$rule'
printf 'uinput\n' > '$modules'
modprobe uinput || true
udevadm control --reload-rules || true
udevadm trigger --subsystem-match=misc --sysname-match=uinput || true
chgrp input /dev/uinput 2>/dev/null && chmod 0660 /dev/uinput || true"
    if [ "$in_group" = 0 ]; then script="$script
usermod -aG input '$user'"; fi
    run sudo sh -c "$script"
    if [ "$in_group" = 0 ]; then
        run mkdir -p "$state_dir"
        run touch "$state_dir/added-to-input-group"
    fi
fi

# Stop the running copy before replacing it.
run systemctl --user stop snippets.service 2>/dev/null || true
run mkdir -p "$(dirname "$bin")" "$unit_dir" "$(dirname "$desktop")"
run install -m 0755 "$src" "$bin"

args=""
[ -n "$config" ] && args=" --config \"$config\""
unit_text="[Unit]
Description=Snippets: type a short code anywhere, get the full text
PartOf=graphical-session.target
After=graphical-session.target
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
ExecStart=$bin$args
Restart=on-failure
RestartSec=3

[Install]
WantedBy=graphical-session.target
"
desktop_text="[Desktop Entry]
Type=Application
Name=Snippets
Comment=Settings of Snippets: your snippets and how they are typed
Exec=$bin$args settings
Icon=accessories-text-editor
Terminal=false
Categories=Utility;Settings;
Keywords=snippets;text;expander;
"
if [ "$dry" = 1 ]; then
    say "  would write $unit:"
    printf '%s\n' "$unit_text" | sed 's/^/    /'
    say "  would write $desktop"
else
    printf '%s' "$unit_text" > "$unit"
    printf '%s' "$desktop_text" > "$desktop"
fi
run systemctl --user daemon-reload
run systemctl --user enable snippets.service

# The settings file exists and is valid?
if [ "$dry" = 0 ]; then
    if [ -n "$config" ]; then "$bin" --config "$config" --check || true; else "$bin" --check || true; fi
fi

# Started now only if this session already has the rights (a new member of the group needs
# a new login first).
if [ -r /dev/uinput ] && [ -w /dev/uinput ] && id -nG | tr ' ' '\n' | grep -qx input; then
    run systemctl --user restart snippets.service
    say "Snippets is running. Right-click its tray icon, or open Snippets from the menu, for the settings."
else
    say ""
    say "Installed. Log out and back in once (the new group counts from the next login):"
    say "Snippets then starts by itself with the desktop."
    say ""
    say "To use it now without logging out (the access lasts until the next reboot):"
    say "  sudo setfacl -m u:$user:rw /dev/uinput /dev/input/event*"
    say "  systemctl --user start snippets"
    say "(setfacl missing? sudo apt install acl)"
fi
