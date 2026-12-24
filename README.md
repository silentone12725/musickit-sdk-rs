# musickit-sdk-rs

An Apple Music engine in Rust, with an HTTP API that any UI can sit on. You write the interface; the engine does the
catalog, sign-in, playback, lossless decryption, caching and exporting.

It is the engine of the [Adam](https://github.com/silentone12725/Adam-desktop) desktop client, and the Rust sibling of
[musickit-sdk-linux](https://github.com/silentone12725/musickit-sdk-linux).

> Not affiliated with Apple or Google. You need your own Apple Music subscription. Read [NOTICE.md](NOTICE.md) before
> building on this: it touches DRM, and the law on that differs by country.

## Quick start

```sh
git clone https://github.com/silentone12725/musickit-sdk-rs
cd musickit-sdk-rs
MUSICKIT_UI_DIR=examples/web-ui cargo run --release -p musickit-server -- --api 20025
```

Open <https://127.0.0.1:20025/ui/>, accept the self-signed certificate once, and browse. Browsing and search work
without signing in; playback and your library need a sign-in (see [docs/API.md](docs/API.md)).

`MUSICKIT_UI_DIR` can be any folder of static files: put your own UI there and it is same-origin with the API.

## What you get

| Area | Endpoints |
|---|---|
| Sign-in as a ready state machine (2FA, dialogs, remember me) | `/api/v1/auth/*` |
| Ready-made pages (home, new, radio, charts, search, album, artist, playlist, library, history) | `/api/v1/pages/*` |
| Play queue: next, previous, shuffle, repeat, stations, autoplay, gapless | `/api/v1/queue/*` |
| The engine's own ALAC/AAC player, with progress events | `/api/v1/vlc/*`, `/api/v1/audio/output` |
| Streams for your own player: AAC, ALAC, Atmos, music videos, live radio | `/api/v1/playback`, `/api/v1/radio/play` |
| Media keys, notifications, Last.fm and ListenBrainz | `/api/v1/integrations/*` |
| Account actions (favourite, suggest less, delete, playlists) | `/api/v1/account/*` |
| Lyrics, artwork, export, cache, headphone EQ, spatial audio | `/api/v1/lyrics`, `/export`, `/cache`, `/eq`, `/spatial` |
| Progress and state as server-sent events | `/api/v1/events` |

**[The guide](docs/GUIDE.md)** walks through building a frontend, with diagrams.

The pages return `{title, sections: [{title, kind, items: [{id, kind, name, subtitle, artwork}]}]}`, so one renderer
draws every screen.

## Embedding it in a Rust app

```rust
use musickit_server::assemble::{ApiServer, ServerConfig};

let server = ApiServer::new(20025, &ServerConfig {
    drm_binary_path: String::new(),
    drm_base_dir: String::new(),
    export_floor_kbps: 0,
    alac_max: 0,
    get_m3u8_from_device: false,
    get_m3u8_all: false,
});
server.start()?;
// ... your app ...
server.stop();
```

## Requirements

- Rust (the version in `rust-toolchain.toml`), a C compiler, and on Linux the ALSA development headers.
- `curl` on the `PATH` (account actions).
- `ffmpeg` for music-video, export and some Atmos paths.
- **Lossless (ALAC) and Atmos:** the C client in `drm/` (`make -C drm libdrm_client.so`). Apple's Android libraries are
  not in this repository; `scripts/fetch-fairplay-libs.sh` downloads them, pinned by checksum. Linux x86-64 is what has
  been tried.
- **AAC and music video:** a Widevine device identity. One extracted from the Android emulator is built in and used
  when there is no other. To use your own, put `device_private_key` and `device_client_id_blob` in
  `~/.config/musickit-sdk-rs/adamplay/`.

## Settings

| Variable | Effect |
|---|---|
| `MUSICKIT_UI_DIR` | Serve this folder at `/ui/` |
| `MUSICKIT_APP_NAME` | The name shown in media controls and notifications |
| `MUSICKIT_LASTFM_KEY`, `MUSICKIT_LASTFM_SECRET` | Your Last.fm application, for scrobbling |
| `MUSICKIT_LASTFM_URL`, `MUSICKIT_LISTENBRAINZ_URL` | A compatible server instead (Libre.fm, self-hosted) |
| `MUSICKIT_ALLOW_LOCAL_ORIGINS=1` | Let a UI on another loopback port (a dev server) call the API |
| `MUSICKIT_API_TOKEN` | Require this token on requests |
| `MUSICKIT_AUTOEQ_WARM=0` | Do not download headphone presets in the background |
| `MUSICKIT_EXPORT_ROOTS` | Folders exports may write to |

## Security

The API listens on loopback only, over TLS with a certificate it makes at start. It has no login of its own unless you
set `MUSICKIT_API_TOKEN`. It refuses non-loopback `Host` headers and foreign browser origins. Do not expose it to a
network.

## How well it is tested

`cargo test --workspace` runs offline against fakes. Tried live on Linux: the signed-out pages, the queue with client
output, and media keys on a private D-Bus session. **Not tried live from this repository:** signing in, the queue with
engine output, stations, account actions, scrobbling, notifications, and the example UI in a browser. Sign-in and
lossless playback are the same code the Adam clients use. Windows is untested.

## Docs

- [docs/GUIDE.md](docs/GUIDE.md): building a frontend, step by step, with diagrams.
- [docs/API.md](docs/API.md): every endpoint.
- [docs/FINDINGS.md](docs/FINDINGS.md): how Apple Music behaves, learned while building a native client.
- [docs/reference/](docs/reference/): file formats, the FFI surface, Widevine notes (written during the port).

## Licence

MIT, see [LICENSE](LICENSE). Third-party parts keep their own licences: [NOTICE.md](NOTICE.md).
