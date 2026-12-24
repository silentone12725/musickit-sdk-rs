# Building a frontend

You draw the screens. The engine signs in, finds the music, keeps the queue, plays, and talks to the desktop.

```mermaid
flowchart LR
    subgraph yours["Your frontend (web, webview, anything that speaks HTTPS)"]
        screens[Screens]
        audio["audio element (optional)"]
    end
    subgraph engine["musickit engine, 127.0.0.1"]
        auth[Sign-in] --- pages[Pages] --- queue[Queue] --- player["ALAC / AAC player"]
        desktop[Media keys, notifications, scrobbling]
    end
    screens -- "requests" --> engine
    engine -- "events (SSE)" --> screens
    audio -- "AAC stream" --- queue
    player --> speakers((Sound card))
    desktop <--> os((Desktop))
    engine <--> apple((Apple Music))
```

A working frontend of this shape is in [`examples/web-ui`](../examples/web-ui/index.html), one file with no build step.

```sh
MUSICKIT_UI_DIR=examples/web-ui cargo run --release -p musickit-server -- --api 20025
```

Then open <https://127.0.0.1:20025/ui/> and accept the certificate once.

## 1. Sign in

Read `GET /auth` and draw whatever `step` says. Every change also arrives as an `auth.changed` event.

```mermaid
stateDiagram-v2
    signedOut --> signingIn: POST /auth/sign-in
    signingIn --> code: Apple wants a code
    signingIn --> choice: Apple shows a dialog
    signingIn --> approve: approve on another device
    signingIn --> signedIn
    code --> signedIn: POST /auth/code
    code --> code: wrong code (wrongCodes goes up)
    choice --> signedOut: Retry on wrong password
    choice --> code: POST /auth/choice
    approve --> signedIn
    signingIn --> signedOut: failed (message, fixUrl)
    code --> signedOut: expired or cancelled
    signedIn --> signedOut: POST /auth/sign-out
```

| `step` | Draw | Then call |
|---|---|---|
| `signedOut` | Email, password, "remember me" if `canRemember`; `message` and `fixUrl` if set | `sign-in` `{email, password, remember}` |
| `signingIn` | A spinner | `cancel` |
| `code` | `codeLength` digit boxes; shake them when `wrongCodes` goes up | `code` `{code}`, `resend`, `text-message` |
| `choice` | `choice.title`, `choice.description`, one button per `choice.buttons` | `choice` `{index}` |
| `approve` | "Approve on your other device" | `cancel` |
| `signedIn` | Your app | `sign-out` |

What the engine does for you: tells a wrong code from a repeated prompt, turns Apple's "check your account" dialog into
a form again without sending the same password twice, pauses after repeated wrong passwords (`pausedSeconds`), gives up
after ten minutes, and, only when asked, keeps the password in the desktop keyring (`secret-tool`) and signs in again at
start. It never writes a password to a file.

## 2. Show pages

Every screen has one shape, so one renderer is enough:

```text
Page
 ├─ title
 └─ sections[]            a shelf or a list
     ├─ title, kind
     └─ items[]           songs, albums, artists, playlists, stations
         ├─ id, kind, name, subtitle
         └─ artwork.url   ← replace {w} {h} {f}
```

```mermaid
flowchart LR
    new["/pages/new, /home, /radio, /search"] -->|"album tapped"| album["/pages/album/{id}"]
    new -->|"artist tapped"| artist["/pages/artist/{id}"]
    new -->|"playlist tapped"| playlist["/pages/playlist/{id}"]
    album -->|"song tapped"| queue["POST /queue"]
    playlist --> queue
    artist --> album
```

## 3. Play

Hand the engine a list and where to start. It keeps the order, shuffle, repeat, stations and autoplay.

```jsonc
POST /queue
{ "source": { "kind": "album", "id": "1441133180" },   // or "playlist", "station"
  "startIndex": 2,                                      // or give "items": [...] from a page
  "output": "engine",                                   // or "client"
  "capabilities": { "lossless": true, "hiRes": true },
  "autoplay": true, "crossfadeMs": 0 }
```

Choose who makes the sound:

| | `output: "engine"` | `output: "client"` |
|---|---|---|
| Audio | Lossless ALAC on the sound card, gapless, crossfade | AAC in your `<audio>` element |
| Your job | Draw the player bar | Also play the current entry and report progress |
| Videos | Skipped | Yours to play |

**Engine output.** The engine loads the next song before this one ends and moves the queue on by itself.

```mermaid
sequenceDiagram
    participant UI as Your UI
    participant E as Engine
    UI->>E: POST /queue (output engine)
    E-->>UI: queue.changed
    loop twice a second
        E-->>UI: player.progress {posMs, lengthMs, playing}
    end
    Note over E: 22 s before the end: opens the next song
    E-->>UI: queue.changed (next index, gapless)
    UI->>E: POST /queue/next, /previous, /jump
```

**Client output.** The engine holds the list; you play it and say how far you are (media keys and scrobbling need that).

```mermaid
sequenceDiagram
    participant UI as Your UI
    participant E as Engine
    UI->>E: POST /queue (output client)
    E-->>UI: {index, current, assetId}
    UI->>E: POST /playback {assetId}
    E-->>UI: {sessionId}
    UI->>E: GET /playback/{sessionId}/audio
    UI->>E: POST /queue/progress {posMs, playing}
    UI->>E: POST /queue/next {ended: true}
    E-->>UI: the next entry
```

### The queue

```text
 played            now                up next
 ┌────┬────┐     ┌──────┐     ┌────┬────┬────┬────┐
 │ 0  │ 1  │     │  2   │     │ 3  │ 4  │ 5  │ 6  │   indices are play order
 └────┴────┘     └──────┘     └────┴────┴────┴────┘
                              ▲ "play next"        ▲ "play later"
                              └──── shuffle mixes this part only ────┘
```

| Action | Call |
|---|---|
| Next, previous (restarts after 3 s) | `POST /queue/next`, `POST /queue/previous` |
| Play an entry | `POST /queue/jump` `{index}` |
| Play next / later | `POST /queue/add` `{items or source, next}` |
| Reorder, remove | `POST /queue/move` `{from,to}`, `DELETE /queue/items/{index}` |
| Shuffle, repeat, autoplay, crossfade | `PUT /queue/mode` `{shuffle, repeat: "off"\|"one"\|"all", autoplay, crossfadeMs}` |
| Pause, resume, seek, volume (engine output) | `POST /vlc/pause`, `/vlc/resume`, `/vlc/seek`, `/vlc/volume` |

A station is refilled as it runs low. With `autoplay`, a queue that is ending carries on as a station of its last song.
Songs that follow each other on one album stay gapless even with crossfade on.

## 4. Live updates

One stream, `GET /events` (`new EventSource('/api/v1/events')`). Each message is `{meta, payload}`.

| Event | When |
|---|---|
| `auth.changed` | The sign-in moved to another step |
| `queue.changed` | Track, order or modes changed |
| `player.progress` | Engine output only, about twice a second; not replayed after a reconnect |
| `remote.command` | Media keys asked for something your player must do (client output) |

## 5. The desktop

```mermaid
flowchart LR
    keys["Media keys, playerctl, KDE Connect"] <--> mpris[MPRIS]
    mpris <--> q[Queue and player]
    q --> notify[Notifications]
    q --> lfm[Last.fm]
    q --> lb[ListenBrainz]
    mpris -. "client output: remote.command" .-> ui[Your UI]
```

Linux only for media keys and notifications.

```sh
curl -k -X PUT https://127.0.0.1:20025/api/v1/integrations -d '{"mediaKeys":true,"notifications":true}'
curl -k -X PUT https://127.0.0.1:20025/api/v1/integrations/listenbrainz -d '{"token":"…"}'
```

Last.fm needs your own application (`MUSICKIT_LASTFM_KEY`, `MUSICKIT_LASTFM_SECRET`):
`POST /integrations/lastfm/start` gives a `url` to open and a `token`; after the person approves it, send the token to
`POST /integrations/lastfm/complete`. A song counts after half of it or four minutes.

Set `MUSICKIT_APP_NAME` to the name the desktop should show.

## Things that catch people out

- The certificate is self-signed. A browser asks once; a desktop shell should pin the one written to
  `MUSICKIT_LOOPBACK_CERT_DIR`.
- A dev server on another port needs `MUSICKIT_ALLOW_LOCAL_ORIGINS=1`.
- Lossless and sign-in need `drm/` built (see the README). `GET /auth` says `available: false` without it.
- AAC in the browser and lossless in the engine are different outputs: pause and seek your own element for the first,
  the `/vlc/*` routes for the second.
