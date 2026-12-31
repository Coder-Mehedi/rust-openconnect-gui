#!/bin/sh
# rust-openconnect-gui installer for Linux (x86_64) and macOS (Apple Silicon).
#
#   curl -fsSL https://raw.githubusercontent.com/Coder-Mehedi/rust-openconnect-gui/main/install.sh | sh
#
# What it does:
#   1. installs openconnect if it is missing (Homebrew, pacman, apt, dnf or zypper)
#   2. downloads the latest release and installs the app: on macOS to
#      /Applications, on Linux to /usr/local/bin with an app-menu entry; both
#      also get the `rust-openconnect-gui` command in /usr/local/bin
#   3. asks whether to add the sudo rule that lets the app start/stop the VPN
#      without a password prompt
#
# Run it again to update. Remove everything with:
#   curl -fsSL https://raw.githubusercontent.com/Coder-Mehedi/rust-openconnect-gui/main/install.sh | sh -s -- --uninstall

set -eu

REPO="Coder-Mehedi/rust-openconnect-gui"
APP="rust-openconnect-gui"
BIN_DIR="/usr/local/bin"
SUDOERS_FILE="/etc/sudoers.d/openconnect-gui"
DESKTOP_FILE="/usr/share/applications/$APP.desktop"
ICON_FILE="/usr/share/icons/hicolor/scalable/apps/$APP.svg"
MAC_APP="${MAC_APP:-/Applications/OpenConnect GUI.app}"   # overridable for testing
# Overridable for testing against a local server.
RELEASE_BASE="${RELEASE_BASE:-https://github.com/$REPO/releases/latest/download}"

say()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# `curl | sh` uses stdin for the script itself, so questions go to the terminal.
ask_yes() {
    # Actually open it: /dev/tty can exist yet fail to open without a terminal.
    if (: < /dev/tty > /dev/tty) 2>/dev/null; then
        printf '%s [Y/n] ' "$1" > /dev/tty
        read -r reply < /dev/tty || reply=n
        case "$reply" in [nN]*) return 1 ;; *) return 0 ;; esac
    fi
    return 1   # no terminal: don't change system settings unasked
}

detect_platform() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os/$arch" in
        Linux/x86_64)  ASSET="$APP-linux-amd64.tar.gz" ;;
        Darwin/arm64)  ASSET="$APP-macos-arm64.tar.gz" ;;
        Darwin/x86_64) die "Intel Macs have no prebuilt download yet — build from source: https://github.com/$REPO#macos" ;;
        *)             die "no prebuilt download for $os/$arch — build from source: https://github.com/$REPO" ;;
    esac
}

find_openconnect() {
    # Same places the app looks (src/vpn.rs), so the sudo rule names the file it runs.
    for p in /opt/homebrew/bin/openconnect /usr/local/bin/openconnect \
             /opt/local/bin/openconnect /opt/local/sbin/openconnect \
             /usr/bin/openconnect /usr/sbin/openconnect /usr/local/sbin/openconnect; do
        if [ -x "$p" ]; then OPENCONNECT="$p"; return 0; fi
    done
    return 1
}

install_openconnect() {
    if find_openconnect; then
        say "openconnect found: $OPENCONNECT"
        return
    fi
    say "openconnect is not installed — installing it"
    if [ "$os" = Darwin ]; then
        command -v brew >/dev/null 2>&1 || die "Homebrew is needed to install openconnect: see https://brew.sh, then run this again"
        brew install openconnect
    elif command -v pacman  >/dev/null 2>&1; then sudo pacman -S --needed --noconfirm openconnect
    elif command -v apt-get >/dev/null 2>&1; then sudo apt-get update && sudo apt-get install -y openconnect
    elif command -v dnf     >/dev/null 2>&1; then sudo dnf install -y openconnect
    elif command -v zypper  >/dev/null 2>&1; then sudo zypper --non-interactive install openconnect
    else die "install openconnect with your package manager, then run this again"
    fi
    find_openconnect || die "openconnect was installed but not found in a standard location"
}

install_app() {
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    say "downloading $ASSET (latest release)"
    # Download to a file first: in `curl | tar` a failed download can still
    # leave tar exiting 0 on empty input.
    curl -fsSL -o "$tmp/$ASSET" "$RELEASE_BASE/$ASSET" \
        || die "download failed: $RELEASE_BASE/$ASSET"
    tar xzf "$tmp/$ASSET" -C "$tmp" || die "could not unpack $ASSET"
    sudo mkdir -p "$BIN_DIR"
    if [ "$os" = Darwin ]; then
        bundle="$tmp/$(basename "$MAC_APP")"
        [ -d "$bundle" ] || die "$ASSET does not contain $(basename "$MAC_APP")"
        say "installing $MAC_APP"
        # /Applications is writable by admin users; only fall back to sudo if not.
        if [ -w /Applications ]; then s=""; else s=sudo; fi
        $s rm -rf "$MAC_APP"
        $s cp -R "$bundle" "$MAC_APP"
        # Keep the terminal command (`rust-openconnect-gui --check`) working.
        sudo rm -f "$BIN_DIR/$APP"
        sudo ln -s "$MAC_APP/Contents/MacOS/$APP" "$BIN_DIR/$APP"
    else
        [ -f "$tmp/$APP" ] || die "$ASSET does not contain $APP"
        say "installing $BIN_DIR/$APP"
        sudo install -m 755 "$tmp/$APP" "$BIN_DIR/$APP"
        sudo mkdir -p "$(dirname "$DESKTOP_FILE")" "$(dirname "$ICON_FILE")"
        sudo install -m 644 "$tmp/$APP.desktop" "$DESKTOP_FILE"
        sudo install -m 644 "$tmp/$APP.svg" "$ICON_FILE"
        command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 >/dev/null 2>&1 || true
        command -v update-desktop-database >/dev/null 2>&1 \
            && sudo update-desktop-database -q "$(dirname "$DESKTOP_FILE")" 2>/dev/null || true
    fi
}

# Is the rule for stopping a single VPN there? Pid 1 is never openconnect, so
# this stops nothing. It is missing in setups made by version 0.1.7 or older.
stop_rule_ok() {
    mkdir -p "$(dirname "$stop_file")"
    echo 1 > "$stop_file"
    case "$(LC_ALL=C sudo -k -n /usr/bin/pkill -INT -F "$stop_file" -x openconnect 2>&1)" in
        *"password is required"*|*"not allowed"*) return 1 ;;
    esac
}

setup_sudoers() {
    # Same path as the app's stop file (src/config.rs).
    if [ "$os" = Darwin ]; then
        stop_file="$HOME/Library/Logs/$APP/stop.pid"
    else
        stop_file="${XDG_STATE_HOME:-$HOME/.local/state}/$APP/stop.pid"
    fi
    # -k: ignore sudo's cached password from the steps above, so this only
    # succeeds when the NOPASSWD rule itself is in place.
    if sudo -k -n "$OPENCONNECT" --version >/dev/null 2>&1 && stop_rule_ok; then
        say "sudo rule already in place"
        return
    fi
    user=$(id -un)
    line="$user ALL=(root) NOPASSWD: $OPENCONNECT *, /usr/bin/pkill -INT -F $stop_file -x openconnect, /usr/bin/pkill -INT -x openconnect"
    echo
    echo "The app starts the VPN with sudo. To do that without asking for your"
    echo "password every time, this line can be added to $SUDOERS_FILE:"
    echo
    echo "    $line"
    echo
    if ! ask_yes "Add it now?"; then
        warn "skipped — the app will show a Setup card with the same command"
        return
    fi
    rule=$(mktemp)
    printf '%s\n' "$line" > "$rule"
    # Validate before installing: a broken sudoers file can lock you out of sudo.
    sudo visudo -cf "$rule" >/dev/null || { rm -f "$rule"; die "sudo rule failed validation; nothing was changed"; }
    group=root; [ "$os" = Darwin ] && group=wheel
    sudo mkdir -p "$(dirname "$SUDOERS_FILE")"
    sudo install -m 440 -o root -g "$group" "$rule" "$SUDOERS_FILE"
    rm -f "$rule"
    say "sudo rule added"
}

uninstall() {
    say "removing $APP"
    sudo rm -f "$BIN_DIR/$APP" "$DESKTOP_FILE" "$ICON_FILE" "$SUDOERS_FILE"
    if [ -d "$MAC_APP" ]; then sudo rm -rf "$MAC_APP"; fi
    say "done. Your settings and saved password are left in place; click"
    say "'Forget password' in the app first if you want the password removed."
}

main() {
    [ "$(id -u)" -ne 0 ] || die "run this as your normal user, not root (it uses sudo when needed)"
    command -v curl >/dev/null 2>&1 || die "curl is required"
    command -v sudo >/dev/null 2>&1 || die "sudo is required"

    if [ "${1:-}" = "--uninstall" ]; then
        uninstall
        return
    fi

    detect_platform
    install_openconnect
    install_app
    setup_sudoers

    echo
    if [ "$os" = Darwin ]; then
        say "installed! Open 'OpenConnect GUI' from Applications, Launchpad or Spotlight"
    else
        say "installed! Open 'OpenConnect GUI' from your app menu or run: $APP"
    fi
    say "to check everything is set up, run: $APP --check"
}

main "$@"
