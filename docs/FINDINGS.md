# Findings from building a native client

Things that were not obvious, for whoever builds the next UI. They describe Apple's services as seen in late 2026 and
may change.

## Catalog and pages

- The web player asks for specific `extend`, `include` and `displayFilter` parameters; without them shelves come back
  empty or without artwork. `/pages/*` sends them for you.
- New and Radio are both the editorial "groupings" resource (`name=music`, `name=radio`). Display kind `488` is the
  unnamed "On Air Now" shelf; `316` is one the web does not draw.
- Signed in, New is personalised only if the user token is sent.
- Search-as-you-type is the suggestions route (`kinds=terms,topResults`), one request per keystroke; full results are a
  second request on submit.
- A library artist (`r.…`) may come without its catalog link: ask with `include=catalog`, else search the name.
- A library album can hold only some of its songs; to play the whole album, use its catalog copy.
- Uploaded videos (interviews, episodes) are answered only to a signed-in listener, and their file URL expires.
- Playlists without artwork: the web draws the first track's cover.

## Account

- Favourite is `/v1/me/favorites?ids[kind]=id` for every kind. "Suggest Less" is a rating of -1.
- Read a rating with `fields[kind]=personalRating` on the item itself, never from a cache.
- Fetch artists fresh: favouriting elsewhere changes them.

## Playback and queue rules used by the Adam clients

- Previous restarts the track when more than about 3 seconds in, else goes back.
- Crossfade applies only when a track ends by itself; a skip is an immediate cut. Music videos always cut.
- Shuffle survives replacing the queue; the chosen song plays first.
- Count a play (scrobble) at half the track or 4 minutes.
- Prepare the track under the pointer on hover: it removes most of the start delay.
- A station is endless: ask for its next songs before the queue runs out.
- A "Create Station" id is `ra.` plus the catalog id.

## Streams and DRM

- Lossless is FairPlay; AAC and music video are Widevine. There is no fallback key: a failed key is an error, never
  garbage audio.
- ALAC fragments arrive with identical decode times; they must be rewritten to increase, or players lose sync after
  about 28 seconds. The engine does this.
- Live radio's fMP4 does not open in ordinary players; the engine hands out ADTS AAC.
- 4K music videos need hardware DRM; 1080p is the reachable maximum.
- Apple rejects a self-generated Widevine identity.

## A UI and the engine

- Serving your UI from the engine (`MUSICKIT_UI_DIR`) avoids CORS and needs the certificate accepted only once. A
  desktop shell can instead pin the certificate the engine writes to `MUSICKIT_LOOPBACK_CERT_DIR`.
- Only loopback origins are accepted. A webview with its own scheme (for example `tauri://`) is refused; proxy through
  your app's backend.
