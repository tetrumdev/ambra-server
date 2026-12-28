# Ambra Server

The self-hosted server behind [AMBRA](https://github.com/tetrumdev/ambra): your local music, one library and playlists across every device, shared playback sessions, lyrics, downloads, AMBRA's own recommendations, and encrypted peer-to-peer access from anywhere.

Streaming services are optional. Each one is a separate program, a **provider plugin**, that the server installs, starts and updates. Without any, the server is a complete home for your own music.

| Provider | Repository |
| --- | --- |
| Qobuz | [ambra-qobuz](https://github.com/tetrumdev/ambra-qobuz) |
| TIDAL | [ambra-tidal](https://github.com/tetrumdev/ambra-tidal) |
| Spotify | [ambra-spotify](https://github.com/tetrumdev/ambra-spotify) |

## Run it

The AMBRA desktop app sets the server up for you: Settings, Connection, **Set up server**.

Without the app, get the server for your computer from [Releases](https://github.com/tetrumdev/ambra-server/releases). On Windows, open the download: it installs itself, starts the server, and adds the `ambra` command to new terminals. Elsewhere, make it executable and put it on your `PATH` as `ambra`. Or build it (Rust and Go 1.27):

```sh
cargo build --manifest-path server/Cargo.toml --release   # server/target/release/ambra
ambra start                 # in the background; `ambra serve` runs it in this terminal
ambra pair qr               # pair a device
ambra providers list        # music providers, installed or not
ambra providers install qobuz && ambra login qobuz
```

`ambra help` lists everything. Upgrading from Ambra 0.6 keeps your logins: the server installs the providers you were signed in to.

## Provider plugins

A plugin is an executable that speaks HTTP over a private Unix socket (a named pipe on Windows). It has its own process, its own private folders and nothing else of the server's. A crash stays in the plugin; the server starts it again, and gives up after five crashes in ten minutes. Audio the service hands out as an address never passes through the plugin, and audio only the plugin can produce is streamed through untouched.

Releases are signed. The server checks the publisher's signature and every file's checksum before anything is unpacked, starts the new version once before switching to it, and goes back by itself when an update keeps failing.

Removing a provider removes its login and caches. Songs, playlists, favourites and history saved from it stay, marked unavailable until it returns.

### Write your own

Depend on `ambra-provider-api` from this repository at a fixed commit, implement `Provider`, and add a `plugin.json`. [`server/examples/demo-plugin.rs`](server/examples/demo-plugin.rs) is a complete provider that needs no account. Run it from its folder while you work on it:

```sh
AMBRA_PLUGIN_PATH=/path/to/unpacked/plugin ambra serve
```

`scripts/package-plugin.py` packages and signs releases, and `.github/workflows/plugin.yml` does it in CI. People install yours with `ambra providers install <owner/repository> --key <your public key>`.

## What is where

| Path | |
| --- | --- |
| `server/` | The server and its command line |
| `server/src/plugins/` | Finds, installs, runs and supervises providers |
| `server/providers/` | What the server knows about providers it can install (data only) |
| `crates/ambra-provider-api/` | The plugin protocol: methods, models, errors, transport. Versioned on its own |
| `crates/ambra-net/`, `vendor/` | Encrypted networking and the peer-to-peer stack |
| `crates/ambra-shared/`, `ambra-vault/`, `ambra-lyric-sync/`, `ambra-connect-discovery/` | Shared with the apps and plugins |
| `docs/` | Networking, lyrics, recommendations, playback across devices |

To work on several AMBRA repositories together, use the workspace script in [ambra](https://github.com/tetrumdev/ambra#development).

## History and license

Extracted from [tetrumdev/ambra](https://github.com/tetrumdev/ambra) with its history: commits keep their authors, dates and messages. Tags up to `v0.6.2` mark what shipped in those AMBRA releases. GPL-3.0; see [LICENSE](LICENSE).
