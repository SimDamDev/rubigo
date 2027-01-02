# Rubigo

<img src="assets/icon-256.png" alt="Rubigo" width="128">

**Fork of [pezzotto.ai launcher](https://github.com/pezzottoai/launcher), by Marco Montanari.**
Thank you, Marco: the launcher, its design and most of its code are his work.

Rubigo is a small cross-platform (Linux, Windows, macOS) installer and launcher for
open-source desktop applications, written in Rust with [egui](https://github.com/emilk/egui).
You browse a curated catalog by topic, install with one click, launch, remove. No account, no
telemetry. It works offline once the catalog is cached. The catalog puts the new wave of
open-source clones rewritten in Rust (the ArtCraft apps, RustGIS, Chord...) next to the
classics (GIMP, Inkscape, LibreOffice, QGIS, Blender...).

*Rubigo* is Latin for rust.

## Why a fork

The pezzotto.ai catalog has not changed since 30 October 2026. Its pinned versions fall behind:
for example, it pins PhotoCraft v0.17.0 while upstream is at v0.23.1. Its weekly check sees
this, but it only prints a warning. This fork keeps its own catalog current, and will add:

- a weekly robot that opens a pull request when a pinned version falls behind;
- an automatic trust score per app (repository age, contributors, OpenSSF Scorecard, fake stars);
- dependency updates for the security advisories reported by `cargo audit`.

Work happens on a private Forgejo instance. This GitHub repository is a push mirror of it.

**Current state:** the launcher loads the Rubigo catalog, a fork of the pezzotto.ai one, signed
with the Rubigo key.

![Rubigo](docs/screenshot.png)

Only apps that can actually be installed on your machine are listed; if some need a package
manager you don't have (Flatpak, winget, Homebrew), the bottom of the page says how many more you'd get.
Ctrl+F (or `/`) searches, Esc clears the search and closes the page of the app.

## Downloads

Builds for every platform will be on the [releases page](https://github.com/SimDamDev/rubigo/releases),
with a rolling [nightly](https://github.com/SimDamDev/rubigo/releases/tag/nightly) from `main`:

| platform | files |
|---|---|
| Linux x86_64, aarch64 | `.deb`, `.AppImage`, portable `.tar.gz` |
| Windows x86_64 | setup `.exe` (NSIS, per-user), `.msi`, portable `.zip` |
| Windows arm64 | setup `.exe`, portable `.zip` |
| macOS Apple Silicon, Intel | `.dmg`, portable `.tar.gz` |

Each release has a `SHA256SUMS.txt`. Builds are not signed with a paid certificate yet:

- macOS: the app is ad-hoc signed. The first time, open it, then go to System Settings → Privacy &
  Security → "Open Anyway" (or run `xattr -dr com.apple.quarantine "/Applications/Rubigo.app"`).
- Windows: SmartScreen asks for confirmation ("More info" → "Run anyway").

## What's in the catalog

The launcher reads its catalog from a second repository: one JSON manifest per app and a JSON
Schema for the format. This is [rubigo-catalog](https://github.com/SimDamDev/rubigo-catalog), a
fork of the pezzotto.ai [launcher-catalog](https://github.com/pezzottoai/launcher-catalog).

The published `index.json` is signed (minisign, Ed25519), and the launcher ships the public
key. The launcher refuses an index with a missing or bad signature, also from the offline
cache. So a mirror, a proxy or a hijacked DNS entry cannot give the launcher a different
catalog. You can check the file yourself:

```sh
minisign -Vm index.json -p keys/rubigo-catalog.pub   # key in the rubigo-catalog repo
```

A signature proves who signed the index, not when. So the launcher also refuses an index older
than the one in its cache, by the `generated` date inside the signed file: an old index and its
valid signature, served again by a mirror or a proxy, cannot bring back old pinned versions.
The launcher then keeps the cached catalog and says why, as when it is offline. With no cache
(first start), or a cache that no longer verifies (after a key change), any signed index is
accepted and becomes the reference.

## How installs work

Each catalog entry lists installers in order of preference. The launcher uses the first one
that matches the OS/architecture and whose tool is present, and falls back to the next one if
it fails:

| kind | how |
|---|---|
| `flatpak` | `flatpak install --user` from Flathub (Flathub remote is added per-user if missing) |
| `winget` | `winget install --id … --exact --silent` |
| `homebrew` | `brew install [--cask]` |
| `download` | fetched by the launcher itself, over https only: the exact file and SHA-256 pinned in the signed catalog, or else the latest GitHub release (checked only against GitHub's own digest); then AppImage/binary made executable, `.zip`/`.tar.gz` extracted, a Windows `.msi` installed without its wizard, or another native installer opened and waited for (an update skips the wizard of NSIS and Inno Setup installers) |

Apps whose downloads are all pinned carry `certified: pinned` in the catalog and show
"pinned release, checked <date>" in their details. In **strict mode** (`--strict` or
`RUBIGO_STRICT=1`) the launcher installs only pinned downloads and never resolves
"latest" at install time. Flatpak, winget and Homebrew installs are unaffected: those package
managers verify their own packages.

Downloaded apps go to the per-user data directory (`~/.local/share/rubigo/apps/<id>` on
Linux, `%APPDATA%\simdam\rubigo\data\apps` on Windows,
`~/Library/Application Support/ch.simdam.rubigo/apps` on macOS). No admin rights are
needed except where winget/Homebrew/a native installer ask for them. What was installed and how
is recorded in `installed.json` in the same directory.

## Updates

When the catalog pins a newer version than the installed one, the app shows an **Update** button,
and the Updates tab counts them. Nothing is updated without your click. Whatever you click, one app is
installed at a time and the others wait; when Windows is busy with another installation, Rubigo waits
too. There is one Rubigo window: starting Rubigo again shows it. While the window installs, the
commands `install`, `update` and `remove` refuse and say so. Closing the window during an installation
asks first: stay, or close after the app in progress. While a setup program is open, Rubigo
names it, and **Stop waiting** lets the others go on without it. After a setup program, Rubigo looks for
the change in the list of installed programs of Windows: without one, the app is "to check", and not said
to be up to date. At the end, the page says what was updated and what was not. The update keeps the
format you installed, and the files the app added to its own directory. If the app is running, also
as a copy in another directory, the update stops and the installed version stays in place; **Close it and update** closes the app,
updates it and opens it again. A window that asks about unsaved work is never forced to close. Rubigo never replaces a version with an
older one.

On Windows, **Installed** also lists the apps of the catalog that were already on your computer:
Rubigo reads the list of installed programs of Windows and compares the names. It can open them, and
update those whose setup program is in the catalog.

For the apps that come from winget (Firefox, VLC, 7-Zip…), Rubigo asks winget which ones have a newer
version, and shows the same **Update** button. winget checks those versions, not Rubigo: the Updates
page says so. Flatpak and Homebrew apps are updated by those tools; Rubigo does not say when they have
a newer version.

Rubigo updates itself too. The signed catalog names its current release, with the SHA-256 of each
file. Rubigo looks for it when it starts, then every half hour, or when you click **Check for
updates**. When it is later than yours, **Update and restart** appears above the menu. This works for a
Windows copy installed with the setup program; the other copies get a link to the release page.

### Should I update?

For each installed app with a newer version, Rubigo gives one of four answers:

- **update now**: the new version ends a published security flaw;
- **you can update**: the new version passed the checks of the catalog;
- **wait**: the version is too recent, the catalog has not checked it yet;
- **do not update**: the version did not pass the checks.

These answers are for the files the catalog pins. For a winget app, Rubigo only says that winget has a
newer version, and only in its window, never in a notification.

On Windows, tick **Tell me, even when Rubigo is closed** on the Updates page to get these answers as
a notification. It is off by default. The task scheduler of Windows then runs `rubigo notify` every
6 hours: it reads the catalog, says each answer once, installs nothing and ends. Untick the box before
you uninstall Rubigo, so that the task goes too.

### Known problems

Some apps do not work well on some computers, because of a bug that is not fixed yet. The catalog can
say so, for a whole system or for some versions of Windows only. The page of the app then shows
**Known problem** above its description, on these systems only, with a link to follow the bug. There
are two levels: part of the app may not work, or the whole app may not work. You can install the app anyway. This is not about
security: the published flaws have their own box.

## Usage

```sh
rubigo                          # GUI
rubigo list                     # apps and how they'd install here (* = installed, ^ = update available)
rubigo install org.qgis.qgis
rubigo run org.qgis.qgis
rubigo update                   # every app, or: rubigo update <id>
rubigo remove org.qgis.qgis
rubigo notify                   # Windows: tell what is new in a notification
rubigo --strict install com.getartcraft.GridCraft   # only if pinned in the catalog
rubigo --catalog ../launcher-catalog    # use a local catalog checkout (or index.json, or a URL)
```

Environment:

- `RUBIGO_CATALOG`: catalog URL/path (default: the published `index.json`). Local
  files and directories are not signature-checked; URLs are.
- `RUBIGO_STRICT=1`: strict mode, see above.
- `RUBIGO_CATALOG_KEY`: minisign public key (base64) for a catalog you sign yourself.
- `RUBIGO_UNSIGNED_CATALOG=1`: skip the signature check. For local testing only; the
  window header then says "unsigned catalog".
- `RUBIGO_RENDERER=wgpu`: use wgpu instead of the default OpenGL renderer.
- `GITHUB_TOKEN`: optional, raises the GitHub API rate limit for release lookups.

## Building

Rust 1.95 or later (required by egui 0.37).

```sh
cargo build --release
```

On Linux you need the X11/Wayland development headers egui uses
(`libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev` on Debian/Ubuntu).

Installers are made with [cargo-packager](https://github.com/crabnebula-dev/cargo-packager)
(config in `[package.metadata.packager]` in `Cargo.toml`):

```sh
cargo install cargo-packager --locked
cargo build --release --target x86_64-unknown-linux-gnu
cargo packager --release --target x86_64-unknown-linux-gnu --formats deb,appimage
```

## Releases

`.github/workflows/release.yml` builds every platform on each push to `main` (the nightly
pre-release) and on each `vX.Y.Z` tag (a versioned release; the version is taken from the tag).
To cut a release: `git tag v0.2.0 && git push origin v0.2.0`.

## Layout

- `src/catalog.rs`: catalog data model (mirrors the catalog's JSON Schema) and loading/caching
- `src/found.rs`: apps installed without Rubigo
- `src/queue.rs`, `src/lock.rs`: one installation at a time, in one window and between two Rubigo
- `src/install.rs`: installers, uninstall, launch, `installed.json`
- `src/ui.rs`: egui front end
- `src/main.rs`: CLI entry point

## History

The launcher started as FOSS Launcher, became pezzotto.ai launcher in October 2026, and was
forked as Rubigo in December 2026. Each rename changed the bundle identifier, binary
name, environment variables and per-user data directory. An older install keeps its own
`installed.json` and is not migrated.

## License

[MIT](LICENSE). No affiliation with pezzotto.ai.
