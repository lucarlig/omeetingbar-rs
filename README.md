# OMeetingBar in Rust

[![CI](https://github.com/lucarlig/omeetingbar-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/lucarlig/omeetingbar-rs/actions/workflows/ci.yml)

Your next meeting in the [Omarchy](https://omarchy.org) bar, an agenda popup, and a fullscreen
alert before a meeting starts.

This is [OMeetingBar](https://github.com/disy-mk/OMeetingBar) by Manuel Knitza with its Python
backend rewritten in Rust. It looks and behaves the same, and needs no Evolution Data Server, no
WebKit and no Python.

![The agenda popup with made-up meetings](preview.png)

## Memory

Measured on one laptop (Apple M1 Pro, Arch Linux ARM) with one Google account and one iCal feed:

| | Original 1.5.0 | This version |
|---|---|---|
| Calendar services that stay running | about 85 MB | 0 MB |
| Peak of one calendar check | 76 MB | 4 MB, or 8 MB when it asks the network |
| Private memory in that peak | 40 MB | 0.4 MB, or 2.7 MB |

Nothing runs on a fixed interval. A check runs when something is due or happens: the next refresh (every
5 minutes, since neither Google nor iCal feeds can call a laptop), midnight, waking from sleep, the
network coming back, a changed setting, a new login, or opening the agenda. One that asks the network
takes a second or two, any other some 15 ms. Most of the peak is the program file and shared system libraries,
which Linux can drop when it needs the memory.

The bar entry, the popup and the alert are still QML, because the Omarchy shell only loads QML. They
run inside the shell.

## Setup

```bash
omarchy plugin add https://github.com/lucarlig/omeetingbar-rs.git --enable
```

Then click "Set up" in the bar. It downloads the program for your computer (4 MB), links it to
`~/.local/bin/omeetingbar`, and creates `~/.config/omarchy/omeetingbar.json` if there is none. It
needs no root rights and changes nothing else. A `~/.local/bin/omeetingbar` that is not from this
plugin is left alone. All that is left is the [Google login](#google-login) or an [iCal feed](#ical-feeds).

Coming from the original: run `omarchy plugin disable io.github.disy-mk.omeetingbar` first. Your
`~/.config/omarchy/omeetingbar.json` keeps working, and `"backend": "eds"` now means `"google"`.
Calendar UIDs in `calendars_exclude` were Evolution's own; use the calendar's name or its Google
calendar ID instead.

GitHub builds the program from the source of each version, for x86_64 and ARM computers
([releases](https://github.com/lucarlig/omeetingbar-rs/releases)). "Set up" installs a download only
if it has the checksum in [program.sha256](program.sha256), which is part of this repository. A file
that is replaced in the release later is refused. To see for yourself which commit a file was built
from:

```bash
gh attestation verify bin/omeetingbar --repo lucarlig/omeetingbar-rs
```

To build it on your computer instead, run `./install.sh --build` in the plugin folder,
`~/.config/omarchy/plugins/io.github.lucarlig.omeetingbar`. That needs Rust.

To update, run `omarchy plugin update io.github.lucarlig.omeetingbar && omarchy restart shell`, then
click "Update the program" in the popup. To remove it, run `./install.sh --uninstall` in the
plugin folder, then `omarchy plugin remove io.github.lucarlig.omeetingbar`. Your settings file stays.

## Google login

Either way you sign in with your default browser. The program only reads your calendars.

**Its own login.** Nothing keeps running. It needs an OAuth client of your own, once:

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project and enable
   the Google Calendar API.
2. Set up the consent screen, and set its publishing status to "In production". Google ends the
   logins of apps in "Testing" after 7 days. Without Google's review, the login page warns that
   the app is not verified.
3. Create an OAuth client of the type "Desktop app" and download its JSON file.
4. Run `omeetingbar login --client FILE`. Later logins need only `omeetingbar login`.

**GNOME Online Accounts.** The simplest way: no OAuth client needed. Install `gnome-online-accounts-gtk`,
open it and add your Google account with the calendar switched on. It is used when there is no login of
the program's own.

GNOME's helper takes some 25 MB and never ends by itself. So this program starts it only to renew its
access, about once an hour, and ends it again a moment later. A helper that another app started is left alone.

The bar shows every calendar of the account, also those that are not ticked in Google Calendar. Hide one
with `calendars_exclude`.

## iCal feeds

Outlook and others offer a private iCal link:

```json
{ "backend": "ics", "ics_urls": ["https://..."], "include_google_calendar": true }
```

`include_google_calendar` adds the Google account to the feeds. A meeting that is in both shows
once. Feeds do not say whether you declined a meeting.

A feed can ask for endless work, such as a meeting that repeats every second for a thousand years. A
series or time zone that takes too much is left out, and the bar's tooltip says that the feed was
read in part only.

## Settings

`~/.config/omarchy/omeetingbar.json`; every key is optional and a save applies at once. Problems
in the file show up in the bar's tooltip.

| Key | Default | Meaning |
|---|---|---|
| `backend` | `"google"` | `google`, `ics` or `demo` (made-up meetings) |
| `ics_urls` | `[]` | iCal links for `ics`; treated as secrets |
| `include_google_calendar` | `false` | With `ics`: read Google as well |
| `lookahead_minutes` | `10080` | How far ahead to look, at most 30 days |
| `refresh_seconds` | `300` | How often Google and the feeds are asked. A click on refresh asks at once, and so does opening the agenda after more than a minute |
| `fetch_interval_seconds` | `60` | After a failed check, try again this soon, 5 to 900; doubles up to 15 minutes |
| `alert_lead_seconds` | `60` | Alert this long before the start |
| `auto_dismiss_seconds` | `90` | The alert closes after this long; `0` for 10 minutes |
| `grace_seconds` | `300` | A meeting that started this long ago still alerts |
| `inhibit_lead_seconds` | `600` | Keep the session from locking this long before the start |
| `sound` | alarm clock | A file, or `false` |
| `notify`, `notify_details` | `true` | Send a notification; with title and place |
| `wake_display` | `true` | Turn the display on for the alert |
| `skip_all_day`, `skip_declined` | `true` | Hide all-day entries; no alert for declined meetings |
| `min_duration_minutes` | `0` | Hide shorter meetings |
| `title_blocklist` | `[]` | Hide meetings with these words in the title |
| `calendars_exclude` | `[]` | Hide calendars, by name or ID |
| `language` | `"auto"` | `"en"` or `"de"` |
| `colors.running`, `colors.upcoming` | `#FF9500`, `#00BEFF` | |
| `widget.warn_minutes`, `widget.max_title_chars`, `widget.hide_when_empty` | `15`, `28`, `true` | The bar entry |

## Commands

```bash
omarchy-shell omeetingbar-agenda toggle   # open or close the agenda
omarchy-shell omeetingbar status          # state as JSON, without titles
omarchy-shell omeetingbar test            # the alert, now
omeetingbar fetch --diagnose              # what works and what does not
omeetingbar fetch --refresh               # ask the network now
omeetingbar fetch --in-seconds 90         # a test meeting in 90 seconds
omeetingbar agenda 2026-01-01             # six weeks of Google Calendar as JSON, for other widgets
omeetingbar login | logout
```

Links to Microsoft Teams open in the Teams web app, everything else in the browser. If there is a
program at `~/.config/omarchy/teams-meeting/teams-meeting-handoff`, it gets the Teams link first.

## Limits

- The alert cannot be drawn over a locked screen. The sound still plays.
- After a reboot the agenda is empty until the first check reaches the network. The local copy is
  kept in memory only.
- Outlook and Teams meetings reach the bar through iCal or Google only.
- `omeetingbar agenda` gives at most 50 entries a day and 256 KB in all. When it leaves some out, the
  status is `partial`.

## Privacy

- The meeting cache and the local copies of Google and the feeds are in `$XDG_RUNTIME_DIR/omeetingbar/`, readable by you
  only and gone after a reboot.
- The program's own login is in `~/.local/state/omeetingbar/google.json`, readable by you only but
  not encrypted. `omeetingbar logout` revokes and deletes it.
- With GNOME Online Accounts, GNOME keeps the login in the GNOME Keyring. This program puts only the access
  token it gets from there into the keyring, for up to an hour, in the part that is only in memory and gone
  after you log out. That token can do whatever you allowed GNOME, not only read calendars.
- Titles, links and feed addresses never appear in this program's error messages. A link is on a command
  line only while a meeting is being opened, and the browser launcher logs it then.
- Requests go to Google and to your feeds, nowhere else.

## Development

```bash
cargo build
LC_ALL=C.UTF-8 TZ=Europe/Berlin cargo test
cargo clippy --all-targets -- -D warnings && cargo fmt --check && cargo deny check
cargo run -- fetch --backend demo --print
```

`tests/fixtures/original.json` holds the answers of the Python original to invented input: 445
calendars, 225 join links and 100 config files. The tests hold the Rust code to them.

GitHub runs the same checks on every push. To release:

1. Set the version in `manifest.json`, `Cargo.toml` and `Service.qml`, commit, and push only the tag
   `v` and that version. GitHub builds the files and publishes them.
2. Put their checksums in the repository, commit, and push `main`. GitHub checks that they belong to
   files built from the tag.

   ```bash
   curl -fsSL https://github.com/lucarlig/omeetingbar-rs/releases/download/v2.3.1/SHA256SUMS > program.sha256
   ```

## License

MIT, see [LICENSE](LICENSE). The views, the agenda format and most of the rules are Manuel
Knitza's work.
