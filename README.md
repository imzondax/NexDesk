<p align="center"><img src="docs/icon.svg" width="96" alt=""></p>
<h1 align="center">NexDesk: RDP and SSH client with tabs for Windows</h1>
<p align="center">Remote desktops and terminals in one window. <b>Built in Rust, super lightweight.</b><br>Free, for Windows 10 and 11, by ZNDX Software.</p>
<p align="center">
  <a href="https://github.com/imzondax/NexDesk/releases"><img src="https://img.shields.io/github/downloads/imzondax/NexDesk/total?label=downloads&color=0b6e77" alt="Total downloads"></a>
  <a href="https://github.com/imzondax/NexDesk/releases"><img src="https://img.shields.io/github/v/release/imzondax/NexDesk?include_prereleases&label=version&color=0b6e77" alt="Newest version"></a>
  <img src="https://img.shields.io/badge/built%20in-Rust-0b6e77?logo=rust" alt="Built in Rust">
  <img src="https://img.shields.io/badge/memory-under%2015%20MB-0b6e77" alt="Memory: under 15 MB with no session open">
  <img src="https://img.shields.io/badge/language-English%20%7C%20Norsk%20bokm%C3%A5l-0b6e77" alt="Languages: English and Norwegian bokmål">
</p>
<p align="center">
  <a href="https://github.com/imzondax/NexDesk/releases"><b>Download</b></a> ·
  <a href="https://imzondax.github.io/NexDesk/"><b>Preview page with video</b></a> ·
  <a href="https://github.com/imzondax/NexDesk/discussions/categories/ideas"><b>Suggest a feature</b></a> ·
  <a href="https://github.com/imzondax/NexDesk/issues/new?template=bug.yml"><b>Report a bug</b></a>
</p>

<p align="center"><a href="https://imzondax.github.io/NexDesk/"><img src="docs/images/preview.webp" width="960" alt="NexDesk opens a remote desktop, then an SSH terminal, finds a third server with quick switch, and changes between the three tabs"></a></p>
<p align="center"><sub>Recorded in NexDesk 0.1.8. The servers and everything on them are made up for the video.</sub></p>

## Built in Rust, super lightweight

NexDesk is one native Windows program. There is no browser engine inside it, and no .NET or Java to install.

| Memory | Processor when idle | Start | Download |
| :---: | :---: | :---: | :---: |
| **Under 15 MB** | **About 0%** | **0.15 seconds** | **9 MB** |

<sub>NexDesk 0.1.7 on a Windows 11 PC, with 200 saved connections and no session open. Memory is what NexDesk reserves for
itself (private bytes); it briefly uses about 45 MB in all while it starts. The first start after a restart takes longer,
and every open session uses more.</sub>

> **Early preview.** The app, its shortcuts and its installer are tested automatically, but signing in to real
> servers has had little testing so far. Please [report problems](https://github.com/imzondax/NexDesk/issues/new?template=bug.yml).

NexDesk is for anyone who looks after more than one server. It uses the remote desktop control and the SSH client that
come with Windows, and adds tabs, saved connections and fast switching.

| Remote desktop | SSH terminal |
| --- | --- |
| [![A remote desktop in a NexDesk tab](docs/images/remote-desktop.webp)](docs/images/remote-desktop.webp) | [![An SSH terminal in a NexDesk tab](docs/images/terminal.webp)](docs/images/terminal.webp) |
| **Your connections** | **Serial, Telnet, Rlogin and Raw** |
| <picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.webp"><img src="docs/images/home-light.webp" alt="The list of saved connections, with online status"></picture> | [![Adding a serial connection to a switch](docs/images/editor.webp)](docs/images/editor.webp) |

## Features

- **Every session in its own tab.** Sessions in the background stay connected, so switching does not reconnect.
- **SSH terminals.** Linux servers and network equipment open in tabs next to remote desktops, with a password or a key
  file. NexDesk uses the OpenSSH client that comes with Windows.
- **Serial, Telnet, Rlogin and Raw.** Connect to the console port of a switch or router with a cable, or to older equipment over
  the network. NexDesk lists the serial ports of your computer.
- **Quick switch.** Press Ctrl+Shift+Space and type a few letters of a name or host.
- **Organised connections.** Favourites, groups, tags, search, and the ones you use most at the top.
- **Import and export.** Bring in `.rdp` files, CSV, and `confCons.xml` from mRemoteNG with its folders. Export everything except
  passwords as CSV, or one connection as `.rdp`.
- **RD Gateway and SSH jump hosts.** Reach servers that are only open from the inside. Remote desktops can use both: write
  `ssh://ola@jump` as the gateway.
- **Sign in without giving the server your password.** Windows login with a smart card, Restricted Admin and Remote Credential
  Guard, for each connection or group. Administrative sessions too.
- **Know where you are.** Mark servers as production or test, and keep notes on servers and groups.
- **Open a whole group at once.**
- **Find the problem.** When a server does not answer, NexDesk shows how far this computer gets, without sending a password.
- **Goes on after a break.** Remote desktops with a saved login reconnect after sleep or a network drop.
- **Connection history.** When you connected, to what, as whom and how it ended, in a CSV file on this computer.
- **Shared logins.** Save `CORP\admin` once, use it for many servers, and change the password in one place.
- **Group defaults.** Choose a login, a gateway, a jump host and the clipboard for a group, and its servers follow.
- **Logs, if you want.** Save what terminals show to text files. Off until you turn it on in Settings.
- **Remembered logins, if you want.** Passwords go in Windows Credential Manager, never in NexDesk's own files.
- **See what is online.** A circle on favourites and the most used servers is green when remote desktop answers and
  red when it does not. NexDesk checks every 30 seconds.
- **Maintain servers, with nothing installed on them.** See which servers miss updates or wait for a restart, for one or many at
  once. Restart, shut down, and wake them with Wake on LAN. Ubuntu, Debian and Proxmox are updated from NexDesk. Windows
  only lets its updates be started on the server itself, so there NexDesk opens the remote desktop.
- **Scan your network.** Find the devices around you with name, IP and MAC address and vendor, see which ones answer to remote desktop, SSH
  or Telnet, and add them as connections or favourites.
- **Copy files over SSH.** Choose Files in the toolbar of an SSH session to browse the server, save its files and send yours.
- **Share your drives, if you want.** Each connection can give the server access to this computer's drives.
- **Shared clipboard.** Copy and paste between this computer and the server. You can turn it off for each connection.
- **English and Norwegian (bokmål).** NexDesk follows the language of Windows, and you can change it in Settings.
- **Updates.** NexDesk asks when a new version is on GitHub, and installs it if you say yes.
- **Light and dark theme**, following Windows or chosen by you.

<details>
<summary><b>What maintenance needs</b></summary>

| Server | Needs |
| --- | --- |
| Windows | An administrator, and PowerShell remoting (port 5985 or 5986), which is on by default in Windows Server. With an IP address or outside a domain: HTTPS (port 5986), or the server in `TrustedHosts` on your computer, which NexDesk never changes. Not through an RD Gateway. |
| Ubuntu, Debian, Proxmox | SSH as root, or as a user who can use `sudo` with the same password. Connect once first, to approve the server's key. Proxmox without a subscription needs its enterprise source turned off. |
| To wake a server | Wake on LAN turned on in its BIOS and network card, and the same local network as your computer. NexDesk learns the MAC address while the server is on. |

</details>

| Shortcut | What it does |
| --- | --- |
| Ctrl+Tab, Ctrl+Shift+Tab | Next or previous session |
| Ctrl+1 to Ctrl+9 | Go to a session |
| Ctrl+Shift+Space | Quick switch |
| Ctrl+Alt+Break | Full screen on or off |

They also work while a remote session has the keyboard. In full screen, Alt+Tab and the Windows key go to the server.

<details>
<summary><b>Shortcuts in terminals</b>, the same as in Windows Terminal</summary>

| Shortcut | What it does |
| --- | --- |
| Ctrl+Shift+C, Ctrl+Insert | Copy. Ctrl+C also copies when text is selected |
| Ctrl+Shift+V, Shift+Insert, Ctrl+V | Paste |
| Ctrl+Shift+A | Select all |
| Ctrl+Plus, Ctrl+Minus, Ctrl+mouse wheel | Larger or smaller text |
| Ctrl+0 | Normal text size |
| Ctrl+Shift+Up, Ctrl+Shift+Down | Scroll one line |
| Shift+Page Up, Shift+Page Down (also with Ctrl) | Scroll one page |
| Ctrl+Shift+Home, Ctrl+Shift+End | Go to the top or bottom |
| Ctrl+Shift+K | Clear what has scrolled away |
| Ctrl+Shift+T | Open another connection |
| Ctrl+Shift+W | Close the tab |
| F11 | Full screen on or off |

</details>

## Install

1. Download `NexDesk-<version>-setup.exe` from [Releases](https://github.com/imzondax/NexDesk/releases).
2. Run it. It installs for your user only and needs no administrator rights.

The installer is not code-signed yet, so Windows may show "Windows protected your PC". Choose **More info** and then
**Run anyway** only if you got the file from this page. Each release lists the file's SHA-256 checksum.

NexDesk needs 64-bit Windows 10 or 11. It has only been tested on Windows 11. SSH also needs
Windows' OpenSSH client, version 8.4 or newer. Run `ssh -V` to see which one you have.

## Security

- Windows' own dialog asks for your password. For SSH you can also type it when you add a connection. NexDesk never
  shows a saved password again.
- Saved passwords are in Windows Credential Manager. The connection database holds no passwords.
- Network Level Authentication is required by default, and Windows warns about certificates it cannot verify.
- The first time you connect to an SSH server, NexDesk shows its fingerprint and asks if you trust it. If the key changes
  later, NexDesk stops and shows both keys. Your SSH password is only sent after that check.
- Telnet, Rlogin and Raw are not encrypted. Others on the network can read everything you type, also passwords. NexDesk says so
  when you add such a connection and while it is open.
- With an SSH jump host, NexDesk checks the fingerprint of both servers, each before its password is sent. An RD Gateway or a
  jump host gets the same login as the server, unless you write another user name for it.
- Passwords are never imported or exported. An exported file still lists your servers and user names. Before an import, NexDesk
  tells you if connections in the file would use a password you have saved or share your drives.
- If a server says that a shared login is wrong, NexDesk forgets its password everywhere, because trying it again could lock
  the account.
- NexDesk only checks servers for updates when you ask, and always asks before it installs, restarts or shuts down. It sends a
  login to one server at a time until one has accepted it, and stops if it is refused. Passwords go to PowerShell and `sudo`
  through a pipe, never on a command line.
- The history of connections is always on. It holds server and user names and no passwords, in `connections.csv` in the folder
  below, and stays on this computer.
- Through an SSH jump host, Windows cannot compare a remote desktop's certificate with its name, so it shows as not verified.
  While the session is open, other programs on this computer can also reach that server's remote desktop port.
- Logs of terminals are off by default. They are plain text in `%LOCALAPPDATA%\KG Tech\NexDesk\logs`, can hold secrets that
  were on the screen, and stay until you delete them.
- For SSH key files, NexDesk only saves where the file is, never what is in it.
- The clipboard is shared unless you turn it off for a connection. Every connected remote desktop can then read what you copy,
  also passwords.
- Drive sharing is off until you turn it on. While it is on, the server can read and change files on all your drives, so
  use it only with servers you trust.
- NexDesk asks GitHub for new versions when it starts and once a day. It sends nothing about you or your connections,
  but GitHub sees your IP address. Updates come over HTTPS from this repository's releases and are not code-signed yet.
- **Malware that runs as your Windows user could still read saved passwords.** This is true for every program that
  uses Credential Manager. Leave "Remember login" off for servers where that matters.

## Ideas and bugs

- **Ideas:** post them on the [suggestion board](https://github.com/imzondax/NexDesk/discussions/categories/ideas), and vote for the ones you want most.
- **Bugs:** use the [bug form](https://github.com/imzondax/NexDesk/issues/new?template=bug.yml). Leave out passwords and server names, because
  everyone can read it.
- **Security problems:** [report them privately](https://github.com/imzondax/NexDesk/security/advisories/new).

## Build it yourself

You need stable Rust with the MSVC toolchain. The installer also needs Python and Inno Setup 6.

```powershell
cargo test --workspace      # The credential test uses Windows Credential Manager and cleans up after itself
cargo build --release       # target\release\nexdesk.exe
installer\build.ps1         # target\installer\NexDesk-<version>-setup.exe
```

| Folder | Contents |
| --- | --- |
| `crates/nexdesk-core` | Connections, ranking, search and storage |
| `crates/nexdesk-credentials` | Windows Credential Manager and the sign-in dialog |
| `crates/nexdesk-rdp` | Remote desktop sessions, using the Windows RDP control, and terminals: SSH through Windows' `ssh.exe`, serial, Telnet, Rlogin and Raw |
| `crates/nexdesk-app` | The app and its Slint user interface |

## Credits

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg" width="120" alt="Made with Slint"></a>

<img src="docs/zndx.svg" width="150" alt="ZNDX Software">

© 2026 ZNDX Software. The licences of the open-source packages are installed with the app.
