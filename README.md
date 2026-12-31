# rust-openconnect-gui

A small desktop app for connecting to a **Cisco AnyConnect VPN** with
[`openconnect`](https://www.infradead.org/openconnect/) on **Linux** and
**macOS**, without using a terminal.

- Type your server, username and password once.
- Your password is saved in the system keyring (the Keychain on macOS).
- After that, connecting is one click, or zero clicks with *Auto-connect*.

---

## Install

### Quick install (Linux and macOS)

Paste this into a terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/Coder-Mehedi/rust-openconnect-gui/main/install.sh | sh
```

The [install script](install.sh):

1. installs `openconnect` if it's missing (with Homebrew on macOS; pacman,
   apt, dnf or zypper on Linux),
2. downloads the latest release and installs the app: on macOS into
   **Applications** (so it's in Launchpad and Spotlight), on Linux into your
   app menu,
3. asks before adding the [sudo rule](#let-the-app-start-the-vpn) that lets
   the app start the VPN without a password prompt.

sudo asks for your password while it installs. Run the same line again to
**update**. Then go to [Connect](#connect).

It works on Linux x86_64 and Apple Silicon Macs. Anywhere else, use the
[manual install](#manual-install).

> On Linux, saving your password also needs a keyring service. GNOME and KDE
> already have one; on a minimal desktop, install `gnome-keyring`.

### Manual install

If you'd rather run each step yourself:

**1. Install openconnect.**

| System | Command |
| --- | --- |
| macOS | `brew install openconnect` (needs [Homebrew](https://brew.sh)) |
| Arch / Manjaro | `sudo pacman -S openconnect` |
| Debian / Ubuntu | `sudo apt install openconnect` |
| Fedora | `sudo dnf install openconnect` |

**2. Install the app.** Pick one:

- **Arch (AUR):** `yay -S rust-openconnect-gui` (or `paru`)
- **Arch (from this repo):** `makepkg -si`
- **Prebuilt download:** get `rust-openconnect-gui-linux-amd64.tar.gz` or
  `rust-openconnect-gui-macos-arm64.tar.gz` from
  [Releases](https://github.com/Coder-Mehedi/rust-openconnect-gui/releases),
  and unpack it.
  - **macOS:** drag **OpenConnect GUI.app** into Applications.
  - **Linux:** copy `rust-openconnect-gui` to `/usr/local/bin`, the `.desktop`
    file to `/usr/share/applications/` and the `.svg` to
    `/usr/share/icons/hicolor/scalable/apps/` so it appears in your app menu
    (on KDE, run `kbuildsycoca6` afterwards).
- **From source** (needs [Rust](https://rustup.rs)):

  ```sh
  git clone https://github.com/Coder-Mehedi/rust-openconnect-gui
  cd rust-openconnect-gui
  cargo build --release
  ```

  Then on **macOS**, build the app and copy it into Applications:

  ```sh
  scripts/macos-app.sh && cp -R "target/release/OpenConnect GUI.app" /Applications/
  ```

  On **Linux**, install the binary (and the `.desktop` file and icon from
  `assets/`, as above):

  ```sh
  sudo install -Dm755 target/release/rust-openconnect-gui /usr/local/bin/rust-openconnect-gui
  ```

  This is also the way to install on Intel Macs and other architectures.

**3. Add the sudo rule** from the next section.

### Let the app start the VPN

Starting a VPN needs administrator (root) rights. The app runs as your normal
user, so it starts openconnect with `sudo`. The quick install does this for
you if you answer yes. Otherwise, run this **once** so sudo lets the app do it
without asking for your password every time:

```sh
OC=$(command -v openconnect)
STOP=~/.local/state/rust-openconnect-gui/stop.pid   # macOS: ~/Library/Logs/rust-openconnect-gui/stop.pid
echo "$USER ALL=(root) NOPASSWD: $OC *, /usr/bin/pkill -INT -F $STOP -x openconnect, /usr/bin/pkill -INT -x openconnect" | sudo tee /etc/sudoers.d/openconnect-gui >/dev/null
sudo chmod 440 /etc/sudoers.d/openconnect-gui
sudo visudo -cf /etc/sudoers.d/openconnect-gui
```

The last command should print **`parsed OK`**. sudo asks for your password
once here, and never again for the VPN.

What this allows: your user can run `openconnect` (to connect) and `pkill` on
openconnect processes only (to disconnect cleanly) as root without a password.
Everything else still asks for your password as usual.

**Updating from 0.1.7 or older?** Run this once more. The rule has a new part
that stops one VPN while another stays connected.

> Until this is done, the app shows a **Setup** card with the same command
> and a copy button. The card disappears once the rule works.

## Connect

1. Open **OpenConnect GUI**: on macOS from Applications, Launchpad or
   Spotlight; on Linux from your app menu. You can also run
   `rust-openconnect-gui` in a terminal.
2. Fill in **Server**, **Username** and **Password**.
3. Tick **Save password in keyring**. You can also tick **Auto-connect at
   launch**.
4. Click **Connect**.

On the first connection the server's certificate is trusted automatically and
remembered, so you won't be asked about it again. macOS may ask once whether
the app can use your Keychain; choose **Always Allow**.

If your VPN asks a second question (such as a 2FA code), type it into the
**Answer** box that appears below the Connect button.

### Several VPNs (profiles)

Use **+ New** next to the profile picker to add another VPN. Each profile has
its own server, username, saved password, pinned certificate and split-tunnel
settings. The **Connections** list shows every profile with its own
**Connect** button; click a name to see its settings and log. You can't edit a
profile while it's connected.

### Two or more VPNs at the same time

Turn on **Split tunnel** in the profiles, list what each VPN is for, and
connect them all. For example, `https://git.company-a.com` in one profile and
`https://wiki.company-b.com` in the other; everything else uses your normal
connection.

- One of them can have split tunnel **off**: it then carries all traffic except
  what the other profiles list. Two of those can't be connected together.
- If the all-traffic VPN is connected first, the others connect *through* it.
  Connect it last if its network blocks other VPNs. Disconnecting it can make
  the others reconnect for a moment.
- The same address, network or VPN-DNS hostname can't be in two connected
  profiles. A smaller network inside a bigger one is fine: the smaller one wins.
- Routing works on IP addresses, not names. Other sites on the same address use
  the same VPN.

### Split tunnel (only some traffic through the VPN)

Tick **Split tunnel** in a profile and list what should use the VPN: IP
addresses, networks (`10.0.0.0/8`), hostnames or URLs. The list starts with
`https://gitlab.vivasoftltd.io`. All other traffic, including DNS, uses your
normal connection.

- **Internal hostnames:** names your normal DNS doesn't know are looked up with
  the VPN's DNS server, just those names. If a name exists in both but should
  use the internal address, tick **Always use this VPN's DNS**. On Linux this
  needs `systemd-resolved`. Browsers with their own "secure DNS" (DNS over
  HTTPS) skip it; turn that off for these sites.

- Hostnames are looked up when you click Connect. If a host's address changes,
  reconnect.
- The list replaces the routes your VPN server sends. Anything you need must be
  on it.
- This needs `vpnc-script`. Arch: `vpnc`. Debian/Ubuntu: `vpnc-scripts`.
  Homebrew: installed with openconnect.

---

## Something not working?

Run the built-in check:

```sh
rust-openconnect-gui --check
```

It shows ✓ or ✗ for each requirement and says what to fix. The same check is
behind the **Preflight** button in the app.

| Problem | Fix |
| --- | --- |
| "sudo: a password is required" | The sudo rule is missing, or `openconnect` moved. Run the quick install again, or [add the rule](#let-the-app-start-the-vpn). |
| "required tools … missing" | Install openconnect (run the quick install again, or see [manual install](#manual-install)). |
| Password isn't saved / keyring error | Linux: make sure `gnome-keyring` (or KWallet) is running. macOS: allow Keychain access when asked. |
| Connection fails after the server changed its certificate | Delete the `servercert` line from the config file (see [Files](#files)). |
| App doesn't appear in the Linux app menu | Run the quick install again (it adds the menu entry), then on KDE run `kbuildsycoca6`. |

The full openconnect output is in the app's log pane and in the log file
listed below.

---

## Good to know

- **Closing the app doesn't disconnect the VPN.** Open the app again and it
  reconnects to the running VPN. Click **Disconnect** to stop it.
- **Your password is never written to a plain file** and never appears on a
  command line. It's kept in the system keyring and passed to openconnect
  directly.

### Files

| What | Linux | macOS |
| --- | --- | --- |
| Settings | `~/.config/rust-openconnect-gui/config.toml` | `~/Library/Application Support/rust-openconnect-gui/config.toml` |
| Log | `~/.local/state/rust-openconnect-gui/openconnect-<profile>.log` | `~/Library/Logs/rust-openconnect-gui/openconnect-<profile>.log` |
| Password | system keyring, entry `rust-openconnect-gui` | Keychain, entry `rust-openconnect-gui` |

Each profile has its own log. It starts fresh once it grows past 5 MiB.

### Uninstall

```sh
curl -fsSL https://raw.githubusercontent.com/Coder-Mehedi/rust-openconnect-gui/main/install.sh | sh -s -- --uninstall
```

This removes the app (on macOS, from Applications), its menu entry and the
sudo rule. If you installed it
from the AUR or with `makepkg`, remove the package with `pacman -R
rust-openconnect-gui` instead. Click **Forget password** in the app before you
remove it if you also want the saved password deleted.

---

## How it works (for the curious)

The app is a thin wrapper around the `openconnect` command. It never runs
as root itself and doesn't implement the VPN protocol.

```
App (your user) ── starts & watches ──▶ sudo -n openconnect … (root)
   password ← system keyring, sent to openconnect over stdin
   output   → log file, shown live in the app
```

- Connect: `sudo -n <path>/openconnect <server> --user=<you> --passwd-on-stdin`
- Disconnect: `sudo -n pkill -INT -F <stop.pid> -x openconnect`, where the file
  names the one process to stop. It is the same as pressing Ctrl-C, so openconnect logs out of the VPN server cleanly.
- Server certificate: the first time, the app accepts it and saves its
  fingerprint, the way SSH does. Later connections pass
  `--servercert=<fingerprint>`, so a different certificate is rejected.

### Security notes

- The `openconnect *` part of the sudo rule allows any openconnect options,
  including `--script`, which runs a script as root. So any program running
  as your user could start openconnect as root. On a personal machine where
  you already have sudo, that adds little risk. To lock it down, replace `*`
  with the exact options your connection uses. You'll then need to update the
  rule whenever the server, username or saved certificate changes.
- The log contains everything openconnect prints. That never includes your
  password, because the password goes in over stdin.
