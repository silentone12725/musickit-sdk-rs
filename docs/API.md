# The HTTP API

Base: `https://127.0.0.1:<port>/api/v1`. JSON in and out. Errors are a status code with a short text body.
`Accept-Language` chooses the language; `?sf=` the storefront (otherwise the signed-in one, else `us`).

## Start-up for a UI

1. `GET /status`, `GET /capabilities`: is the engine up, what can it decrypt.
2. `GET /events`: a server-sent event stream for progress and state.
3. Sign in (below) if you want playback or the library.

## Signing in

- `POST /drm/authenticate` `{"email","password"}` starts a sign-in. Never store or log these.
- `GET /drm/status` shows the state; when it asks for a code, `POST /drm/challenge` `{"reply":"123456"}`.
- `POST /drm/authenticate/cancel`, `POST /drm/logout`, `POST /drm/forget-device`.

A UI that already holds MusicKit JS tokens can hand them over instead:
`POST /library/token` `{"musicUserToken","developerToken"}`. The developer token is otherwise fetched by the engine.

## Pages

All return `{kind, title, sections[], nextOffset?, total?}`; a section has `id, kind, title?, items[]`; an item has
`id, kind, name, subtitle?, artwork?{url,width,height}`. In an artwork URL, replace `{w}`, `{h}` and `{f}`.

| Route | Parameters | Sign-in |
|---|---|---|
| `GET /pages/home` | `limit` | yes |
| `GET /pages/recommendation/{id}` | | yes |
| `GET /pages/new`, `/pages/radio`, `/pages/genres` | | no |
| `GET /pages/charts` | `genre`, `limit` | no |
| `GET /pages/search/landing` | | no |
| `GET /pages/search/suggestions` | `term` | no |
| `GET /pages/search` | `term`, `scope=library`, `types`, `limit`, `offset` | library scope only |
| `GET /pages/album/{id}`, `/pages/artist/{id}` | | no |
| `GET /pages/playlist/{id}` | `pl.` catalog, `p.` library playlist, `l.` library album | library ids |
| `GET /pages/room/{id}`, `/pages/music-video/{id}` | | no |
| `GET /pages/library`, `/pages/library/{kind}` | `limit`, `offset` | yes |
| `GET /pages/history` | | yes |

## Account

`kind` is one of `songs albums artists playlists music-videos` or the same with `library-`.

| Route | Body or parameters |
|---|---|
| `GET /account/rating` | `kind`, `id` → `{rating}`: 1 favourite, -1 suggest less, 0 neither |
| `PUT /account/favorite` | `{"kind","id","on"}` |
| `PUT /account/suggest-less` | `{"kind","id","on"}` |
| `DELETE /account/library/{kind}/{id}` | |
| `GET /account/playlists`, `/account/profile` | |
| `POST /account/stations/{id}/next` | the next songs of a station |
| `GET /account/uploaded-videos/{id}` | `maxHeight` → `{url}` (expires: ask each time) |

## Playback

**Stream to your UI**

```http
POST /playback
{"assetId":"1440833098","capabilities":{"lossless":false,"hiRes":false,"video":false,"atmos":false}}
```

returns `201 {"sessionId", "codec", "sampleRate", ...}`; then `GET /playback/{sessionId}/audio` (byte ranges work) and
`DELETE /playback/{sessionId}` when done. A browser `<audio>` element plays AAC; ALAC needs a player that decodes it.

**Let the engine play** (lossless, to its own sound card)

`POST /vlc/load` `{"sessionId","startMs","queueNext","crossfadeMs","crossfadeAdaptive"}`, then `/vlc/pause`,
`/vlc/resume`, `/vlc/stop`, `GET /vlc/time`, `POST /vlc/seek` `{"posMs","sessionId"}`, `POST /vlc/volume`
`{"volume"}`. The `vlc` in the name is historical: there is no VLC. `GET`/`PUT /audio/output` picks the device.

**Live radio:** `POST /radio/play` `{"stationId","stationHash","drm"}` (the hash is in the station's catalog entry;
`drm:false` for outside broadcasters). The engine plays it.

## Other

`GET /lyrics/{id}`, `/metadata/{id}`, `/artwork/{id}`, `/audioanalysis/{id}`; `/export`; `/cache/*`; `/eq*`,
`/spatial`, `/cavern`; `/library/ingest`, `/library/status`. The full route list is in
`crates/server/src/handlers/mod.rs` and `contract/routes.json`.
